// SPDX-License-Identifier: Apache-2.0
//! The gRPC plane: streaming query execution and query-document control.
//!
//! Three rules, each with a scenario in the `grpc` conformance tier:
//!
//! - **A refusal is an answer.** It rides the stream as a `Refusal` message
//!   and the call completes OK, exactly as REST returns it in a 200 body.
//!   gRPC status codes are for the transport and the caller's own mistakes —
//!   UNAUTHENTICATED, UNIMPLEMENTED for a role that does not serve this
//!   plane, INVALID_ARGUMENT for an intent that does not convert,
//!   DEADLINE_EXCEEDED.
//! - **The path is the REST path.** Both planes call
//!   [`crate::execute::execute_intent`]; the only thing this file adds is
//!   turning its progress calls into events.
//! - **Cancellation is native.** The execution runs in its own task and the
//!   stream owns that task; when the client drops the stream, the task is
//!   aborted at its next await. A budget unit reserved for it is reclaimed by
//!   the sweep, which is the documented failure direction.

use crate::state::AppState;
use munarium_matrix_proto::v1::matrix_query_server::{MatrixQuery, MatrixQueryServer};
use munarium_matrix_proto::v1::{execute_event::Event, ExecuteEvent, ExecuteRequest};
use munarium_matrix_proto::{convert, v1 as pb};
use munarium_matrix_types::contract::QueryIntent;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use tokio_stream::Stream;
use tonic::{Request, Response, Status};

pub struct MatrixQuerySvc {
    state: Arc<AppState>,
}

impl MatrixQuerySvc {
    pub fn server(state: Arc<AppState>) -> MatrixQueryServer<Self> {
        MatrixQueryServer::new(Self::new(state))
    }

    pub(crate) fn new(state: Arc<AppState>) -> Self {
        Self { state }
    }
}

/// A stream that aborts the task feeding it when it is dropped. This is what
/// makes a client's cancellation reach the execution rather than leaving it
/// to run to completion for nobody.
struct AbortOnDrop {
    inner: tokio_stream::wrappers::ReceiverStream<Result<ExecuteEvent, Status>>,
    handle: tokio::task::JoinHandle<()>,
}

impl Stream for AbortOnDrop {
    type Item = Result<ExecuteEvent, Status>;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Pin::new(&mut self.inner).poll_next(cx)
    }
}

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

fn metadata_str<'a, T>(req: &'a Request<T>, key: &str) -> Option<&'a str> {
    req.metadata().get(key).and_then(|v| v.to_str().ok())
}

fn authenticate<T>(state: &AppState, req: &Request<T>) -> Result<crate::state::Caller, Status> {
    let bearer = metadata_str(req, "authorization").and_then(|v| v.strip_prefix("Bearer "));
    let caller = state
        .authenticate(bearer)
        .map_err(|p| Status::unauthenticated(p.detail))?;
    let headers = req.metadata().clone().into_headers();
    crate::operator::check_expected_tenant(&caller, &headers)
        .map_err(|problem| Status::permission_denied(problem.slug().replace('-', "_")))?;
    Ok(caller.with_decision_id(crate::rest::decision_id(&headers)))
}

#[tonic::async_trait]
impl MatrixQuery for MatrixQuerySvc {
    type ExecuteStream = Pin<Box<dyn Stream<Item = Result<ExecuteEvent, Status>> + Send>>;

    async fn run_query_document(
        &self,
        req: Request<pb::RunQueryDocumentRequest>,
    ) -> Result<Response<pb::RunQueryDocumentResponse>, Status> {
        if !self.state.config.role.serves_control() {
            return Err(Status::unimplemented(
                "role does not serve query-document control",
            ));
        }
        let caller = authenticate(&self.state, &req)?;
        let request_id = metadata_str(&req, "x-munarium-request-id").map(String::from);
        let inner = req.into_inner();
        // The role check is journaled like REST's (1.6.0).
        let rec = crate::rest::op_record("enqueue_query_document", request_id.clone(), "grpc")
            .asset("QueryDocument", &inner.name);
        crate::rest::checked(&self.state, &caller, caller.require_rw(), rec)
            .await
            .map_err(|e| Status::permission_denied(e.0.detail))?;
        let date = chrono::NaiveDate::parse_from_str(&inner.slice, "%Y-%m-%d");
        let outcome = match date {
            Ok(date) if date.to_string() == inner.slice => {
                crate::query_documents::enqueue_slice(
                    &self.state,
                    &caller,
                    &inner.name,
                    date,
                    request_id,
                    "grpc",
                )
                .await
            }
            _ => {
                let r = munarium_matrix_core::Refusal::invalid(
                    "asset_invalid",
                    "slice must use YYYY-MM-DD",
                );
                crate::query_documents::journal_refusal(
                    &self.state,
                    &caller,
                    &inner.name,
                    request_id,
                    "grpc",
                    &r,
                )
                .await;
                Err(r)
            }
        };
        use pb::run_query_document_response::Outcome;
        let outcome = match outcome {
            Ok(accepted) => Outcome::JobId(
                accepted
                    .jobs
                    .into_iter()
                    .next()
                    .ok_or_else(|| Status::internal("enqueue returned no job"))?,
            ),
            Err(refusal) => Outcome::Refusal((&refusal).into()),
        };
        Ok(Response::new(pb::RunQueryDocumentResponse {
            outcome: Some(outcome),
        }))
    }

    async fn list_query_document_slices(
        &self,
        req: Request<pb::ListQueryDocumentSlicesRequest>,
    ) -> Result<Response<pb::ListQueryDocumentSlicesResponse>, Status> {
        if !self.state.config.role.serves_control() {
            return Err(Status::unimplemented(
                "role does not serve query-document control",
            ));
        }
        let caller = authenticate(&self.state, &req)?;
        let inner = req.into_inner();
        use pb::list_query_document_slices_response::Outcome;
        let outcome =
            match crate::query_documents::list_slices(&self.state, &caller, &inner.name).await {
                Ok(page) => {
                    let mut slices = Vec::with_capacity(page.slices.len());
                    for s in page.slices {
                        let refusal = s
                            .refusal
                            .map(serde_json::from_value::<munarium_matrix_core::Refusal>)
                            .transpose()
                            .map_err(|_| Status::internal("stored refusal is malformed"))?;
                        slices.push(pb::QueryDocumentSlice {
                            slice: s.slice,
                            job_id: s.job_id,
                            state: s.state,
                            refusal: refusal.as_ref().map(Into::into),
                            path: s.path,
                            published: s.published,
                        });
                    }
                    Outcome::Result(pb::QueryDocumentSlices { slices })
                }
                Err(refusal) => Outcome::Refusal((&refusal).into()),
            };
        Ok(Response::new(pb::ListQueryDocumentSlicesResponse {
            outcome: Some(outcome),
        }))
    }

    async fn execute(
        &self,
        req: Request<ExecuteRequest>,
    ) -> Result<Response<Self::ExecuteStream>, Status> {
        // Control-only roles expose document-control RPCs but not Execute.
        if !self.state.config.role.serves_query() {
            return Err(Status::unimplemented(format!(
                "role '{:?}' does not serve the query plane",
                self.state.config.role
            )));
        }

        let caller = authenticate(&self.state, &req)?;
        let request_id = metadata_str(&req, "x-munarium-request-id").map(String::from);

        let inner = req.into_inner();
        // The role check is journaled like REST's (1.6.0).
        let rec = crate::rest::op_record("execute", request_id.clone(), "grpc");
        let rec = match &inner.intent {
            Some(intent) if intent.kind() == pb::IntentKind::StructuredQuery => {
                rec.asset("QueryContract", &inner.contract)
            }
            _ => rec.untyped_ref(&inner.contract),
        };
        crate::rest::checked(&self.state, &caller, caller.require_rw(), rec)
            .await
            .map_err(|e| Status::permission_denied(e.0.detail))?;
        let intent: QueryIntent = inner
            .intent
            .ok_or_else(|| Status::invalid_argument("intent is required"))?
            .try_into()
            .map_err(|e: convert::ConvertError| Status::invalid_argument(e.0))?;
        let name = inner.contract;
        if name.is_empty() {
            return Err(Status::invalid_argument("contract is required"));
        }

        let (tx, rx) = tokio::sync::mpsc::channel::<Result<ExecuteEvent, Status>>(32);
        let state = self.state.clone();
        use tracing::Instrument;
        let handle = tokio::spawn(
            async move {
                let _ = tx.send(Ok(convert::progress("authenticated"))).await;
                let ptx = tx.clone();
                let outcome = crate::execute::execute_intent(
                    &state,
                    &caller,
                    &name,
                    &intent,
                    request_id,
                    "grpc",
                    |stage| {
                        // Progress is best-effort: a client that is not reading
                        // fast enough loses a stage, never the answer.
                        let _ = ptx.try_send(Ok(convert::progress(stage)));
                    },
                )
                .await;
                let terminal = match outcome {
                    Ok(block) => match pb::EvidenceBlock::try_from(&block) {
                        Ok(b) => Ok(ExecuteEvent {
                            event: Some(Event::Block(b)),
                        }),
                        Err(e) => Err(Status::internal(format!(
                            "the block did not convert to the wire form: {e}"
                        ))),
                    },
                    Err(refusal) => Ok(ExecuteEvent {
                        event: Some(Event::Refusal((&refusal).into())),
                    }),
                };
                let _ = tx.send(terminal).await;
            }
            .in_current_span(),
        );

        Ok(Response::new(Box::pin(AbortOnDrop {
            inner: tokio_stream::wrappers::ReceiverStream::new(rx),
            handle,
        })))
    }
}

/// The tonic server for this plane: the query service, health, reflection.
///
/// With `tls` it binds the port itself and serves only connections that
/// completed a TLS handshake (ALPN `h2`); without it, plain HTTP/2 as in 1.5.
pub async fn serve(
    state: Arc<AppState>,
    addr: std::net::SocketAddr,
    tls: Option<Arc<rustls::ServerConfig>>,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    match tls {
        Some(config) => {
            let tcp = tokio::net::TcpListener::bind(addr).await?;
            serve_tls_on(state, tcp, config, shutdown).await
        }
        None => {
            router(state)
                .await
                .serve_with_shutdown(addr, shutdown)
                .await?;
            Ok(())
        }
    }
}

/// Serve TLS on a listener that is already bound, so a caller (a test) can
/// bind port 0 and know the port without racing for a released one.
pub(crate) async fn serve_tls_on(
    state: Arc<AppState>,
    tcp: tokio::net::TcpListener,
    config: Arc<rustls::ServerConfig>,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let incoming = crate::tls::TlsListener::new(tcp, config)?.into_incoming();
    router(state)
        .await
        .serve_with_incoming_shutdown(incoming, shutdown)
        .await?;
    Ok(())
}

/// The services the gRPC plane serves, transport aside.
async fn router(
    state: Arc<AppState>,
) -> tonic::transport::server::Router<
    tower::layer::util::Stack<crate::correlation::RpcLayer, tower::layer::util::Identity>,
> {
    let (mut health_reporter, health_service) = tonic_health::server::health_reporter();
    health_reporter
        .set_serving::<MatrixQueryServer<MatrixQuerySvc>>()
        .await;
    let reflection = tonic_reflection::server::Builder::configure()
        .register_encoded_file_descriptor_set(munarium_matrix_proto::v1::FILE_DESCRIPTOR_SET)
        // Health too, or reflection lists a plane that answers and an operator
        // cannot reach it: `grpcurl -plaintext host:50151 grpc.health.v1.Health/Check`
        // resolves the method through reflection and got "target server does
        // not expose service" while the service was, in fact, serving. Found
        // by installing the Helm chart on a real cluster (2026-08-30) and
        // running the command the gRPC guide prints.
        .register_encoded_file_descriptor_set(tonic_health::pb::FILE_DESCRIPTOR_SET)
        .build_v1()
        .expect("the embedded descriptor set is valid");

    tonic::transport::Server::builder()
        .layer(crate::correlation::RpcLayer(
            crate::correlation::trust_inbound(),
        ))
        .add_service(health_service)
        .add_service(reflection)
        .add_service(MatrixQuerySvc::server(state))
}

#[cfg(test)]
mod query_document_tests {
    use super::*;
    use crate::config::{AuthMode, Config, Role};
    use munarium_matrix_store::MatrixStore;

    fn service(role: Role) -> MatrixQuerySvc {
        let config = Config {
            role,
            http_addr: "127.0.0.1:0".into(),
            ops_addr: "127.0.0.1:0".into(),
            grpc_addr: None,
            database_url: Some("postgres://unused".into()),
            db_max_conns: 1,
            auth: AuthMode::Disabled,
            server_url: None,
            server_token_ref: None,
            server_inline_seal_bytes: Default::default(),
            target_server_version: "0.3.0".into(),
            max_concurrency: 8,
            egress_default_deny: true,
            log_format_json: false,
            instance_id: "test".into(),
            file_root: None,
            folder_root: None,
            static_token_file: None,
            promotion_min_identity_precision: 0.95,
            promotion_min_value_conformance: 0.99,
            operator: None,
            transport: crate::tls::Transport::plaintext(),
        };
        MatrixQuerySvc {
            state: AppState::new(config, MatrixStore::disconnected_for_tests()),
        }
    }

    #[tokio::test]
    #[ignore = "needs MUNARIUM_MATRIX_TEST_DATABASE_URL for a disposable PostgreSQL database"]
    async fn rest_and_grpc_share_query_document_jobs_and_slice_status() {
        use crate::config::StaticToken;
        use axum::{body::Body, http::Request as HttpRequest};
        use munarium_matrix_types::Asset;
        use tower::ServiceExt;

        let url = std::env::var("MUNARIUM_MATRIX_TEST_DATABASE_URL")
            .expect("set a disposable test database URL");
        let store = MatrixStore::connect(&url, 4).await.unwrap();
        store.migrate().await.unwrap();
        let tenant = format!("query-document-parity-{}", uuid::Uuid::new_v4());
        let today = chrono::Utc::now().date_naive();
        let yesterday = today.pred_opt().unwrap();
        let document_yaml = include_str!("../../../fixtures/query-documents/document.yaml")
            .replace("2026-09-30", &yesterday.to_string())
            .replace("2026-10-31", &today.to_string());
        for yaml in [
            include_str!("../../../fixtures/query-documents/joined-contract.yaml"),
            include_str!("../../../fixtures/query-documents/events-contract.yaml"),
            document_yaml.as_str(),
        ] {
            let asset = munarium_matrix_types::parse_asset(yaml).unwrap();
            assert!(munarium_matrix_types::is_valid(&asset.validate()));
            store.apply_asset(&tenant, &asset, yaml).await.unwrap();
        }
        assert!(matches!(
            munarium_matrix_types::parse_asset(&document_yaml).unwrap(),
            Asset::QueryDocument(_)
        ));
        let mut config = service(Role::All).state.config.clone();
        config.auth = AuthMode::Static(vec![StaticToken {
            token: "parity-fixture-token".into(),
            tenant: tenant.clone(),
            role: "rw".into(),
        }]);
        let state = AppState::new(config, store.clone());
        let grpc = MatrixQuerySvc {
            state: state.clone(),
        };
        let mut run = Request::new(pb::RunQueryDocumentRequest {
            name: "fictional-pipeline".into(),
            slice: yesterday.to_string(),
        });
        run.metadata_mut().insert(
            "authorization",
            "Bearer parity-fixture-token".parse().unwrap(),
        );
        let outcome = grpc
            .run_query_document(run)
            .await
            .unwrap()
            .into_inner()
            .outcome
            .unwrap();
        let pb::run_query_document_response::Outcome::JobId(grpc_job) = outcome else {
            panic!("gRPC did not queue the slice")
        };
        let response = crate::rest::router(state.clone())
            .oneshot(
                HttpRequest::get("/v1/query-documents/fictional-pipeline/slices")
                    .header("authorization", "Bearer parity-fixture-token")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let status: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(status["slices"][0]["job_id"], grpc_job);
        assert_eq!(status["slices"][0]["state"], "queued");

        let response = crate::rest::router(state)
            .oneshot(
                HttpRequest::post("/v1/query-documents/fictional-pipeline/runs")
                    .header("authorization", "Bearer parity-fixture-token")
                    .header("x-munarium-console-session", "legacy")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::json!({"slice": today.to_string()}).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let accepted: munarium_matrix_types::dto::JobAccepted =
            serde_json::from_slice(&body).unwrap();
        let actor = accepted
            .principal
            .expect("REST run returns an acting principal");
        assert_eq!(actor.tenant, tenant);
        assert_eq!(actor.roles, ["rw"]);
        assert_eq!(actor.actor, format!("shared:{tenant}:rw"));
        assert_eq!(actor.via, "server-console-shared");
        let rest_job = accepted.jobs[0].as_str();
        let mut list = Request::new(pb::ListQueryDocumentSlicesRequest {
            name: "fictional-pipeline".into(),
        });
        list.metadata_mut().insert(
            "authorization",
            "Bearer parity-fixture-token".parse().unwrap(),
        );
        let outcome = grpc
            .list_query_document_slices(list)
            .await
            .unwrap()
            .into_inner()
            .outcome
            .unwrap();
        let pb::list_query_document_slices_response::Outcome::Result(result) = outcome else {
            panic!("gRPC did not list slices")
        };
        assert_eq!(result.slices.len(), 2);
        assert_eq!(result.slices[0].job_id.as_deref(), Some(grpc_job.as_str()));
        assert_eq!(result.slices[1].job_id.as_deref(), Some(rest_job));
        assert_eq!(result.slices[1].state, "queued");
        for table in ["sync_jobs", "assets", "journal"] {
            let query = format!("DELETE FROM matrix.{table} WHERE tenant_id = $1");
            sqlx::query(&query)
                .bind(&tenant)
                .execute(store.pool())
                .await
                .unwrap();
        }
    }

    #[tokio::test]
    async fn document_control_is_role_gated_and_returns_typed_refusals() {
        let request = || {
            Request::new(pb::RunQueryDocumentRequest {
                name: "report".into(),
                slice: "not-a-date".into(),
            })
        };
        let denied = service(Role::Query)
            .run_query_document(request())
            .await
            .unwrap_err();
        assert_eq!(denied.code(), tonic::Code::Unimplemented);
        let response = service(Role::Control)
            .run_query_document(request())
            .await
            .unwrap()
            .into_inner();
        let Some(pb::run_query_document_response::Outcome::Refusal(refusal)) = response.outcome
        else {
            panic!("expected refusal")
        };
        assert_eq!(refusal.code, "asset_invalid");
        let status = service(Role::Control)
            .execute(Request::new(pb::ExecuteRequest {
                contract: "x".into(),
                intent: None,
            }))
            .await
            .err()
            .unwrap();
        assert_eq!(status.code(), tonic::Code::Unimplemented);
    }

    /// The gRPC plane journals what it refuses before the shared body runs
    /// (1.6.0): a role check on RunQueryDocument and Execute, and a slice
    /// that is not a date, each with the request id the caller sent.
    #[tokio::test]
    #[ignore = "needs MUNARIUM_MATRIX_TEST_DATABASE_URL for a disposable PostgreSQL database"]
    async fn refusal_journal_grpc_refusals_carry_their_code_and_request_id() {
        use crate::config::StaticToken;

        let url = std::env::var("MUNARIUM_MATRIX_TEST_DATABASE_URL")
            .expect("set a disposable test database URL");
        let store = MatrixStore::connect(&url, 3).await.unwrap();
        store.migrate().await.unwrap();
        let tenant = format!("rj-grpc-{}", uuid::Uuid::new_v4().simple());
        let mut config = service(Role::All).state.config.clone();
        config.auth = AuthMode::Static(
            [("rj-grpc-rw", "rw"), ("rj-grpc-ro", "ro")]
                .map(|(token, role)| StaticToken {
                    token: token.into(),
                    tenant: tenant.clone(),
                    role: role.into(),
                })
                .to_vec(),
        );
        let grpc = MatrixQuerySvc {
            state: AppState::new(config, store.clone()),
        };
        fn signed<T>(message: T, token: &str) -> Request<T> {
            let mut req = Request::new(message);
            let md = req.metadata_mut();
            md.insert("authorization", format!("Bearer {token}").parse().unwrap());
            md.insert("x-munarium-request-id", "rj-grpc-request".parse().unwrap());
            md.insert(
                "x-munarium-decision-id",
                "rj-grpc-decision".parse().unwrap(),
            );
            req
        }
        let run = |slice: &str| pb::RunQueryDocumentRequest {
            name: "missing".into(),
            slice: slice.into(),
        };

        let denied = grpc
            .run_query_document(signed(run("2026-01-01"), "rj-grpc-ro"))
            .await
            .err()
            .unwrap();
        assert_eq!(denied.code(), tonic::Code::PermissionDenied);
        let Some(pb::run_query_document_response::Outcome::Refusal(r)) = grpc
            .run_query_document(signed(run("not-a-date"), "rj-grpc-rw"))
            .await
            .unwrap()
            .into_inner()
            .outcome
        else {
            panic!("a malformed slice was not refused")
        };
        assert_eq!(r.code, "asset_invalid");
        let denied = grpc
            .execute(signed(
                ExecuteRequest {
                    contract: "missing".into(),
                    ..Default::default()
                },
                "rj-grpc-ro",
            ))
            .await
            .err()
            .unwrap();
        assert_eq!(denied.code(), tonic::Code::PermissionDenied);

        let rows = store
            .list_journal(
                &tenant,
                &munarium_matrix_store::journal::JournalQuery {
                    refusals_only: true,
                    limit: 50,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let mut seen: Vec<_> = rows
            .iter()
            .map(|r| {
                assert_eq!(r.via.as_deref(), Some("grpc"), "{r:#?}");
                assert_eq!(r.request_id.as_deref(), Some("rj-grpc-request"), "{r:#?}");
                assert_eq!(r.decision_id.as_deref(), Some("rj-grpc-decision"), "{r:#?}");
                assert_eq!(r.asset_ref.as_deref(), Some("missing"), "{r:#?}");
                (
                    r.kind.as_str(),
                    r.refusal_code.as_deref().unwrap_or_default(),
                )
            })
            .collect();
        seen.sort();
        assert_eq!(
            seen,
            [
                ("enqueue_query_document", "asset_invalid"),
                ("enqueue_query_document", "forbidden"),
                ("execute", "forbidden"),
            ]
        );
    }
}
