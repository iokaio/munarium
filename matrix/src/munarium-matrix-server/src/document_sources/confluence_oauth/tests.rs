// SPDX-License-Identifier: Apache-2.0

use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

use axum::{
    http::{header::AUTHORIZATION, HeaderMap, StatusCode},
    routing::{get, post},
    Json, Router,
};
use chrono::{TimeDelta, Utc};
use munarium_matrix_docsource::http::{EgressPolicy, HttpClient};
use munarium_matrix_docsource_confluence::verify_oauth_session;
use munarium_matrix_store::{registry::confluence_grant_id, MatrixStore};
use munarium_matrix_types::{parse_asset, Asset};
use tokio::{sync::Notify, task::JoinHandle};

use super::*;
use crate::document_sources::confluence::tests::ASSET;

const INITIAL: &str = "fictional-initial-grant";
const ROTATED: &str = "fictional-rotated-grant";

struct Fixture {
    db: MatrixStore,
    store: PostgresRefreshStore,
    key_var: String,
    initial_var: String,
}

impl Fixture {
    async fn new() -> Self {
        static MIGRATED: tokio::sync::OnceCell<()> = tokio::sync::OnceCell::const_new();
        let url = std::env::var("MUNARIUM_MATRIX_DOCSOURCE_TEST_DATABASE_URL")
            .expect("requires the disposable -Postgres database");
        let db = MatrixStore::connect(&url, 5)
            .await
            .expect("connect to test database");
        MIGRATED
            .get_or_init(|| async {
                db.migrate().await.expect("test migrations");
            })
            .await;
        let id = uuid::Uuid::new_v4().simple().to_string();
        let key_id = format!("CONF_KEY_{id}").to_uppercase();
        let key_var = format!("MUNARIUM_MATRIX_SECRET_{key_id}");
        let initial_var = format!("MUNARIUM_MATRIX_TEST_CONF_INITIAL_{id}");
        std::env::set_var(&key_var, hex::encode([3; 32]));
        std::env::set_var(&initial_var, format!("{INITIAL}\r\n"));
        let tenant = format!("confluence-{id}");
        let yaml = ASSET.replace("CONF_KEY", &key_id);
        let asset = parse_asset(&yaml).unwrap();
        let Asset::DocumentSource(source) = &asset else {
            unreachable!()
        };
        assert!(asset.validate().is_empty());
        db.apply_asset(&tenant, &asset, &yaml).await.unwrap();
        let store = PostgresRefreshStore {
            pool: db.pool().clone(),
            tenant,
            asset_name: source.metadata.name.clone(),
            asset_version: 1,
            grant_id: confluence_grant_id(source).unwrap(),
            key_id,
            initial_ref: SecretRef::Env(initial_var.clone()),
        };
        Self {
            db,
            store,
            key_var,
            initial_var,
        }
    }

    async fn seed(&self) -> OAuthSession {
        self.store
            .refresh(None, rotation(INITIAL))
            .await
            .expect("initial exchange")
    }

    async fn row(&self) -> Option<(i64, Vec<u8>)> {
        sqlx::query_as(
            "SELECT generation, sealed_tokens FROM matrix.confluence_oauth_tokens
             WHERE tenant_id = $1 AND asset_name = $2",
        )
        .bind(&self.store.tenant)
        .bind(&self.store.asset_name)
        .fetch_optional(self.db.pool())
        .await
        .unwrap()
    }

    async fn apply_version(&self, yaml: &str) -> PostgresRefreshStore {
        let yaml = yaml.replace("CONF_KEY", &self.store.key_id);
        let asset = parse_asset(&yaml).unwrap();
        let Asset::DocumentSource(source) = &asset else {
            unreachable!()
        };
        self.db
            .apply_asset(&self.store.tenant, &asset, &yaml)
            .await
            .unwrap();
        PostgresRefreshStore {
            asset_version: source.metadata.version.try_into().unwrap(),
            grant_id: confluence_grant_id(source).unwrap(),
            ..self.store.clone()
        }
    }

    async fn wait_on_token_row(
        &self,
        contender: &JoinHandle<Result<OAuthSession>>,
        query: &str,
    ) -> bool {
        timeout(DB_TIMEOUT, async {
            loop {
                let blocked: bool = sqlx::query_scalar(
                    "SELECT EXISTS (
                         SELECT 1 FROM pg_stat_activity
                         WHERE datname = current_database() AND wait_event = 'transactionid'
                           AND query LIKE $1
                     )",
                )
                .bind(query)
                .fetch_one(self.db.pool())
                .await
                .unwrap();
                if blocked || contender.is_finished() {
                    return blocked;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap_or(false)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        std::env::remove_var(&self.key_var);
        std::env::remove_var(&self.initial_var);
    }
}

fn rotation(expected: &'static str) -> RefreshExchange {
    Box::new(move |value| {
        Box::pin(async move {
            assert!(
                value.as_str() == expected,
                "exchange used the wrong refresh credential"
            );
            Ok(OAuthRotation {
                refresh_token: ROTATED.to_owned().into(),
                access: Some(access()),
            })
        })
    })
}

fn access() -> OAuthAccess {
    OAuthAccess {
        token: "fictional-access".to_owned().into(),
        scope: "read:page:confluence".into(),
        expires_at: Utc::now() + TimeDelta::minutes(5),
    }
}

fn no_exchange() -> RefreshExchange {
    Box::new(|_| panic!("unexpected OAuth exchange"))
}

struct Endpoint {
    address: String,
    calls: Arc<AtomicUsize>,
    entered: Arc<Notify>,
    release: Arc<Notify>,
    task: JoinHandle<()>,
}

impl Endpoint {
    async fn start(expected: &'static str, status: StatusCode, pause_first: bool) -> Self {
        let calls = Arc::new(AtomicUsize::new(0));
        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let handler = {
            let (calls, entered, release) = (calls.clone(), entered.clone(), release.clone());
            move |Json(token): Json<String>| async move {
                assert!(
                    token == expected,
                    "HTTP exchange used the wrong refresh credential"
                );
                let call = calls.fetch_add(1, Ordering::SeqCst);
                if pause_first && call == 0 {
                    entered.notify_one();
                    release.notified().await;
                }
                if call == 0 {
                    status
                } else {
                    StatusCode::OK
                }
            }
        };
        let app = Router::new().route("/token", post(handler));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}/token", listener.local_addr().unwrap());
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            address,
            calls,
            entered,
            release,
            task,
        }
    }

    fn exchange(&self) -> RefreshExchange {
        let url = self.address.parse().unwrap();
        let http = HttpClient::new(
            EgressPolicy::new(vec!["127.0.0.1".into()]),
            Default::default(),
        )
        .unwrap();
        Box::new(move |token| {
            Box::pin(async move {
                let request = http.request(axum::http::Method::POST, url).json(&token);
                let response =
                    http.send_without_token(request, DB_TIMEOUT)
                        .await
                        .map_err(|error| {
                            if error == DocError::Invalid {
                                DocError::Denied
                            } else {
                                error
                            }
                        })?;
                if response.status() != StatusCode::OK {
                    return Err(DocError::Denied);
                }
                Ok(OAuthRotation {
                    refresh_token: "fictional-next-grant".to_owned().into(),
                    access: Some(access()),
                })
            })
        })
    }
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn concurrent_refreshers_share_one_committed_generation() {
    let fixture = Fixture::new().await;
    let seed = fixture.seed().await;
    let endpoint = Endpoint::start(ROTATED, StatusCode::OK, true).await;
    let refresh = || {
        let store = fixture.store.clone();
        let exchange = endpoint.exchange();
        tokio::spawn(async move { store.refresh(Some(seed.generation), exchange).await })
    };
    let first = refresh();
    tokio::time::timeout(DB_TIMEOUT, endpoint.entered.notified())
        .await
        .unwrap();
    let second = refresh();
    // Observe the PostgreSQL row wait while the first transaction is still
    // inside HTTP. A second HTTP call would complete before the first is released.
    let waited = fixture
        .wait_on_token_row(&second, "%FROM matrix.confluence_oauth_tokens%")
        .await;
    endpoint.release.notify_one();
    let a = first.await.unwrap();
    let b = second.await.unwrap();
    assert_eq!(
        endpoint.calls.load(Ordering::SeqCst),
        1,
        "two HTTP refreshes for one generation"
    );
    assert!(waited, "the second replica never waited on the row");
    let a = a.expect("the first replica got a session");
    let b = b.expect("the second replica got a session");
    assert_eq!(a.generation, seed.generation + 1);
    assert_eq!(a.generation, b.generation);
    assert!(a.access.token == b.access.token);
    assert_eq!(fixture.row().await.unwrap().0, a.generation);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn failed_http_exchange_rolls_back_rotation() {
    let fixture = Fixture::new().await;
    let seed = fixture.seed().await;
    let old = fixture.row().await.unwrap();
    let endpoint = Endpoint::start(ROTATED, StatusCode::BAD_REQUEST, false).await;
    let result = fixture
        .store
        .refresh(Some(seed.generation), endpoint.exchange())
        .await;
    assert_eq!(result.err(), Some(DocError::Denied));
    assert_eq!(endpoint.calls.load(Ordering::SeqCst), 1);
    assert!(
        fixture.row().await.unwrap() == old,
        "failed HTTP exchange changed the row"
    );
    assert!(fixture
        .store
        .refresh(Some(seed.generation), rotation(ROTATED))
        .await
        .is_ok());
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn failed_commit_reports_rebootstrap_and_does_not_replay() {
    let fixture = Fixture::new().await;
    let seed = fixture.seed().await;
    let previous = fixture.row().await.unwrap();
    let name = format!("test_confluence_commit_{}", uuid::Uuid::new_v4().simple());
    sqlx::query(&format!(
        "CREATE FUNCTION matrix.{name}() RETURNS trigger LANGUAGE plpgsql AS
         $$ BEGIN RAISE EXCEPTION 'test deferred commit failure'; END; $$",
    ))
    .execute(fixture.db.pool())
    .await
    .unwrap();
    sqlx::query(&format!(
        "CREATE CONSTRAINT TRIGGER {name} AFTER UPDATE ON matrix.confluence_oauth_tokens
         DEFERRABLE INITIALLY DEFERRED FOR EACH ROW WHEN (NEW.tenant_id = '{}')
         EXECUTE FUNCTION matrix.{name}()",
        fixture.store.tenant
    ))
    .execute(fixture.db.pool())
    .await
    .unwrap();
    let endpoint = Endpoint::start(ROTATED, StatusCode::OK, false).await;
    let result = fixture
        .store
        .refresh(Some(seed.generation), endpoint.exchange())
        .await;
    sqlx::query(&format!(
        "DROP TRIGGER {name} ON matrix.confluence_oauth_tokens"
    ))
    .execute(fixture.db.pool())
    .await
    .unwrap();
    sqlx::query(&format!("DROP FUNCTION matrix.{name}()"))
        .execute(fixture.db.pool())
        .await
        .unwrap();
    assert_eq!(result.err(), Some(DocError::OAuthRebootstrapRequired));
    assert_eq!(endpoint.calls.load(Ordering::SeqCst), 1);
    assert!(
        fixture.row().await.unwrap() == previous,
        "a failed commit changed the row"
    );
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn wrong_key_and_cross_grant_ciphertext_fail_closed() {
    let fixture = Fixture::new().await;
    fixture.seed().await;
    std::env::set_var(&fixture.key_var, hex::encode([4; 32]));
    assert_eq!(
        fixture.store.refresh(None, no_exchange()).await.err(),
        Some(DocError::Denied)
    );
    std::env::set_var(&fixture.key_var, hex::encode([3; 32]));
    let (generation, sealed) = fixture.row().await.unwrap();
    let next = fixture
        .apply_version(
            &ASSET
                .replace("version: 1", "version: 2")
                .replace("identity: sample-grant", "identity: another-grant"),
        )
        .await;
    assert!(
        fixture.row().await.is_none(),
        "retired grant retained its row"
    );
    sqlx::query(
        "INSERT INTO matrix.confluence_oauth_tokens
         (tenant_id, asset_name, asset_version, grant_id, key_id, generation, sealed_tokens)
         VALUES ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(&next.tenant)
    .bind(&next.asset_name)
    .bind(next.asset_version)
    .bind(&next.grant_id)
    .bind(&next.key_id)
    .bind(generation)
    .bind(sealed)
    .execute(fixture.db.pool())
    .await
    .unwrap();
    assert_eq!(
        next.refresh(None, no_exchange()).await.err(),
        Some(DocError::Denied)
    );
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn asset_versions_preserve_the_same_grant_and_removal_deletes_it() {
    let fixture = Fixture::new().await;
    let seed = fixture.seed().await;
    let next = fixture
        .apply_version(&ASSET.replace("version: 1", "version: 2").replace(
            "fullScanIntervalSeconds: \"60\"",
            "fullScanIntervalSeconds: \"120\"",
        ))
        .await;
    let kept = next
        .refresh(None, no_exchange())
        .await
        .expect("same grant was preserved");
    assert_eq!(kept.generation, seed.generation);
    assert_eq!(
        fixture.store.refresh(None, no_exchange()).await.err(),
        Some(DocError::Denied)
    );
    sqlx::query(
        "DELETE FROM matrix.assets WHERE tenant_id = $1 AND kind = 'DocumentSource' AND name = $2",
    )
    .bind(&next.tenant)
    .bind(&next.asset_name)
    .execute(fixture.db.pool())
    .await
    .unwrap();
    assert!(
        fixture.row().await.is_none(),
        "asset deletion retained its credential"
    );
    assert_eq!(
        next.refresh(None, no_exchange()).await.err(),
        Some(DocError::Denied)
    );
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn bootstrap_reads_the_reference_until_the_first_commit() {
    let fixture = Fixture::new().await;
    std::env::remove_var(&fixture.initial_var);
    assert_eq!(
        fixture.store.refresh(None, no_exchange()).await.err(),
        Some(DocError::Denied)
    );
    assert!(fixture.row().await.is_none());
    std::env::set_var(&fixture.initial_var, INITIAL);
    let seed = fixture.seed().await;
    assert_eq!(seed.generation, 1);
    let (_, sealed) = fixture.row().await.unwrap();
    assert!(!sealed
        .windows(ROTATED.len())
        .any(|window| window == ROTATED.as_bytes()));
    std::env::remove_var(&fixture.initial_var);
    let renewed = fixture
        .store
        .refresh(Some(seed.generation), rotation(ROTATED))
        .await;
    assert_eq!(renewed.unwrap().generation, 2);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn cached_access_401_exchanges_the_rejected_generation_once() {
    let fixture = Fixture::new().await;
    let original = fixture.seed().await;
    let checks = Arc::new(AtomicUsize::new(0));
    let app = Router::new().route(
        "/oauth/token/accessible-resources",
        get({
            let checks = checks.clone();
            move |headers: HeaderMap| async move {
                let call = checks.fetch_add(1, Ordering::SeqCst);
                let bearer = headers
                    .get(AUTHORIZATION)
                    .and_then(|value| value.to_str().ok());
                match (call, bearer) {
                    (0, Some("Bearer fictional-access")) => StatusCode::UNAUTHORIZED,
                    (1, Some("Bearer fictional-replacement")) => StatusCode::OK,
                    _ => panic!("unexpected accessible-resources request"),
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!(
        "http://{}/oauth/token/accessible-resources",
        listener.local_addr().unwrap()
    );
    let fake = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let http = HttpClient::new(
        EgressPolicy::new(vec!["127.0.0.1".into()]),
        Default::default(),
    )
    .unwrap();
    let exchanges = Arc::new(AtomicUsize::new(0));
    let result = verify_oauth_session(
        &fixture.store,
        None,
        || {
            let exchanges = exchanges.clone();
            Box::new(move |refresh| {
                Box::pin(async move {
                    exchanges.fetch_add(1, Ordering::SeqCst);
                    assert!(refresh.as_str() == ROTATED);
                    Ok(OAuthRotation {
                        refresh_token: "fictional-next-grant".to_owned().into(),
                        access: Some(OAuthAccess {
                            token: "fictional-replacement".to_owned().into(),
                            ..access()
                        }),
                    })
                })
            })
        },
        |access| {
            let request = http
                .request(axum::http::Method::GET, address.parse().unwrap())
                .header(
                    AUTHORIZATION,
                    format!("Bearer {}", access.token.as_str()).parse().unwrap(),
                );
            http.send_without_token_with_status(request, DB_TIMEOUT)
        },
    )
    .await;
    fake.abort();
    assert_eq!(
        result.expect("cached token is recovered").0,
        original.generation + 1
    );
    assert_eq!(exchanges.load(Ordering::SeqCst), 1);
    assert_eq!(checks.load(Ordering::SeqCst), 2);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn concurrent_bootstrap_waits_for_commit_or_takes_over_after_rollback() {
    for status in [StatusCode::OK, StatusCode::BAD_REQUEST] {
        let fixture = Fixture::new().await;
        let endpoint = Endpoint::start(INITIAL, status, true).await;
        let start = || {
            let store = fixture.store.clone();
            let exchange = endpoint.exchange();
            tokio::spawn(async move { store.refresh(None, exchange).await })
        };
        let first = start();
        timeout(DB_TIMEOUT, endpoint.entered.notified())
            .await
            .unwrap();
        let second = start();
        let waited = fixture
            .wait_on_token_row(&second, "%INSERT INTO matrix.confluence_oauth_tokens%")
            .await;
        endpoint.release.notify_one();
        let first = first.await.unwrap();
        let second = second
            .await
            .unwrap()
            .expect("the waiting replica obtained an access token");
        assert!(
            waited,
            "the second replica never reached the bootstrap insert"
        );
        assert_eq!(second.generation, 1);
        match status {
            StatusCode::OK => {
                assert!(!first.unwrap().reused);
                assert!(second.reused);
                assert_eq!(endpoint.calls.load(Ordering::SeqCst), 1);
            }
            _ => {
                assert_eq!(first.err(), Some(DocError::Denied));
                assert!(!second.reused);
                assert_eq!(endpoint.calls.load(Ordering::SeqCst), 2);
            }
        }
        assert_eq!(fixture.row().await.unwrap().0, 1);
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn ciphertext_copied_to_another_tenant_is_denied() {
    let origin = Fixture::new().await;
    origin.seed().await;
    let destination = Fixture::new().await;
    let store = PostgresRefreshStore {
        key_id: origin.store.key_id.clone(),
        ..destination.store.clone()
    };
    sqlx::query(
        "INSERT INTO matrix.confluence_oauth_tokens
             (tenant_id, asset_name, asset_version, grant_id, key_id, generation, sealed_tokens)
         SELECT $1, asset_name, asset_version, grant_id, key_id, generation, sealed_tokens
         FROM matrix.confluence_oauth_tokens WHERE tenant_id = $2 AND asset_name = $3",
    )
    .bind(&store.tenant)
    .bind(&origin.store.tenant)
    .bind(&origin.store.asset_name)
    .execute(destination.db.pool())
    .await
    .unwrap();
    assert_eq!(
        store.refresh(None, no_exchange()).await.err(),
        Some(DocError::Denied)
    );
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn expired_cached_access_forces_a_new_exchange() {
    let fixture = Fixture::new().await;
    fixture
        .store
        .refresh(
            None,
            Box::new(|_| {
                Box::pin(async {
                    Ok(OAuthRotation {
                        refresh_token: ROTATED.to_owned().into(),
                        access: Some(OAuthAccess {
                            expires_at: Utc::now() - TimeDelta::seconds(1),
                            ..access()
                        }),
                    })
                })
            }),
        )
        .await
        .unwrap();
    let next = fixture
        .store
        .refresh(None, rotation(ROTATED))
        .await
        .unwrap();
    assert_eq!(next.generation, 2);
    assert!(!next.reused);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn switching_to_api_token_removes_the_oauth_row() {
    let fixture = Fixture::new().await;
    fixture.seed().await;
    let yaml = ASSET.replace("version: 1", "version: 2")
        .replace("authMode: oauth", "authMode: apiToken")
        .replace("      clientId: sample-app\n", "")
        .replace(
            "      clientSecret: CONF_CLIENT\n      encryptionKey: CONF_KEY\n      initialRefreshToken: CONF_INITIAL",
            "      email: CONF_EMAIL\n      token: CONF_TOKEN",
        );
    let asset = parse_asset(&yaml).unwrap();
    assert!(asset.validate().is_empty());
    fixture
        .db
        .apply_asset(&fixture.store.tenant, &asset, &yaml)
        .await
        .unwrap();
    assert!(fixture.row().await.is_none());
    assert_eq!(
        fixture.store.refresh(None, no_exchange()).await.err(),
        Some(DocError::Denied)
    );
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn dropping_the_caller_during_exchange_still_persists_the_rotation() {
    let fixture = Fixture::new().await;
    let seed = fixture.seed().await;
    let endpoint = Endpoint::start(ROTATED, StatusCode::OK, true).await;
    let store = fixture.store.clone();
    let exchange = endpoint.exchange();
    let caller = tokio::spawn(async move { store.refresh(Some(seed.generation), exchange).await });
    timeout(DB_TIMEOUT, endpoint.entered.notified())
        .await
        .unwrap();
    caller.abort();
    assert!(matches!(caller.await, Err(error) if error.is_cancelled()));
    endpoint.release.notify_one();
    let next = fixture.store.refresh(None, no_exchange()).await.unwrap();
    assert!(next.reused);
    assert_eq!(next.generation, seed.generation + 1);
    assert_eq!(fixture.row().await.unwrap().0, next.generation);
    assert_eq!(endpoint.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn malformed_supersession_cannot_delete_the_live_grant() {
    let fixture = Fixture::new().await;
    let seed = fixture.seed().await;
    let original = fixture.row().await.unwrap();
    for yaml in [
        ASSET.replace("authMode: oauth", "authMode: OAuth"),
        ASSET.replace("590f8f82-c617-4644-a186-b23546194053", "invalid-cloud-id"),
        ASSET.replace("      spaceId: \"42\"", "      spaceID: \"42\""),
    ] {
        let yaml = yaml
            .replace("version: 1", "version: 2")
            .replace("CONF_KEY", &fixture.store.key_id);
        let asset = parse_asset(&yaml).unwrap();
        assert!(
            !asset.validate().is_empty(),
            "asset validation missed malformed Confluence settings"
        );
        let applied = fixture
            .db
            .apply_asset(&fixture.store.tenant, &asset, &yaml)
            .await;
        assert!(
            fixture.row().await.is_some_and(|row| row == original),
            "malformed asset changed the stored grant"
        );
        assert!(
            applied.is_err(),
            "store applied malformed Confluence settings"
        );
        let current = fixture.store.refresh(None, no_exchange()).await.unwrap();
        assert_eq!(current.generation, seed.generation);
    }
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL"]
async fn a_retained_grant_refuses_a_key_change_without_superseding_the_asset() {
    let fixture = Fixture::new().await;
    let seed = fixture.seed().await;
    let original = fixture.row().await.unwrap();
    let yaml = ASSET
        .replace("version: 1", "version: 2")
        .replace("CONF_KEY", "CONF_REPLACEMENT_KEY");
    let asset = parse_asset(&yaml).unwrap();
    assert!(asset.validate().is_empty());
    let applied = fixture
        .db
        .apply_asset(&fixture.store.tenant, &asset, &yaml)
        .await;
    assert!(
        matches!(applied, Err(munarium_matrix_store::StoreError::Conflict(message)) if message.contains("encryption key"))
    );
    assert!(
        fixture.row().await.unwrap() == original,
        "rejected key change altered the token row"
    );
    let current = fixture.store.refresh(None, no_exchange()).await.unwrap();
    assert_eq!(current.generation, seed.generation);
}
