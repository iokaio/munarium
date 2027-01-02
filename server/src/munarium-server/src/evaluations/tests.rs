// SPDX-License-Identifier: Apache-2.0
//! Evaluations from the upload to the result, against PostgreSQL and a
//! scripted model. All texts are fictional.
use super::*;
use crate::{
    config::{AuthMode, StaticRole},
    dashboard::evaluations::encode,
    providers_api::usage_tests::test_config,
    sessions_api::clearview_c1_tests::{fixture, indexed, Fixture},
};
use axum::{
    body::to_bytes,
    http::{header::CACHE_CONTROL, Response},
};
use std::sync::Mutex;

const MARK: &str = "zqkey7731";
const MANAGER: &str = "evaluation-manager";
const READER: &str = "evaluation-reader";
const ANSWER: &str = "The orchid nebula is described [alpha].";

/// The workers of all tests share a database, and a Server takes the
/// questions of every tenant. Only one test at a time has runs at work.
static ALONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct Setup {
    f: Fixture,
    state: Arc<AppState>,
    router: axum::Router,
}

fn page_value(page: &str, name: &str) -> String {
    let start = format!(r#"name="{name}" value=""#);
    page.split_once(&start)
        .unwrap_or_else(|| panic!("no {name} in {page}"))
        .1
        .split_once('"')
        .unwrap()
        .0
        .to_owned()
}

fn questions(mark: &str) -> Value {
    json!({"schema_version":1,"cases":[
        {"id":"right","ask":"orchid nebula","split":"test",
         "expect":{"exact_answers":[ANSWER],"cite_any":["alpha.txt"]}},
        {"id":"wrong","ask":"orchid nebula evidence","split":"test",
         "expect":{"exact_answers":[mark],"cite_any":[format!("{mark}.txt")]}}]})
}

impl Setup {
    async fn new(url: String) -> Self {
        let f = fixture(url.clone()).await;
        let state = Self::server(&url, &f, MANAGER).await;
        // Work that an earlier test left behind.
        sqlx::query("DELETE FROM evaluation_runs")
            .execute(state.pg_pool().unwrap())
            .await
            .unwrap();
        let router = crate::rest::router(state.clone());
        Self { f, state, router }
    }

    /// A Server of the same database whose management token is `manager`.
    async fn server(url: &str, f: &Fixture, manager: &str) -> Arc<AppState> {
        let auth = AuthMode::Static(vec![
            (manager.into(), f.tenant.clone(), StaticRole::Mgmt),
            (READER.into(), f.tenant.clone(), StaticRole::Rw),
            ("elsewhere".into(), "another".into(), StaticRole::Mgmt),
        ]);
        let mut config = test_config(Some(url.into()), auth, false);
        config.token_secret = Some("fixture-secret-for-evaluations".into());
        AppState::new(config).await.unwrap()
    }

    fn pool(&self) -> &PgPool {
        self.state.pg_pool().unwrap()
    }

    async fn send(
        &self,
        method: &str,
        path: &str,
        token: &str,
        kind: &str,
        body: String,
    ) -> Response<Body> {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header("authorization", format!("Bearer {token}"))
            .header("x-munarium-uid", "operator")
            .header("content-type", kind)
            .body(Body::from(body))
            .unwrap();
        self.router.clone().oneshot(request).await.unwrap()
    }

    async fn get(&self, path: &str, token: &str) -> (u16, String) {
        let reply = self.send("GET", path, token, "text/plain", "".into()).await;
        let status = reply.status().as_u16();
        (status, text(reply).await)
    }

    async fn upload(&self, file: &str, delete_keys: bool) -> Response<Body> {
        let (_, form) = self.get("/admin/evaluations/new", MANAGER).await;
        assert!(form.contains("backup"), "{form}");
        let csrf = page_value(&form, "_csrf");
        let mut fields = vec![
            ("_csrf", csrf.as_str()),
            ("runbook", "hidden@1"),
            ("file", file),
            ("uid", "asker"),
            ("access_level", "0"),
            ("compartments", ""),
            ("max_calls", "1000"),
            ("extra_calls", "0"),
            ("parallel", "1"),
        ];
        if delete_keys {
            fields.push(("delete_keys", "1"));
        }
        let (kind, body) = encode(&fields);
        self.send("POST", "/admin/evaluations/new", MANAGER, &kind, body)
            .await
    }

    /// Uploads a question file and returns the path of the run's page.
    async fn stored(&self, file: &Value, delete_keys: bool) -> String {
        let reply = self.upload(&file.to_string(), delete_keys).await;
        let to = reply.headers().get("location").cloned();
        let status = reply.status();
        let Some(to) = to else {
            panic!("{status} {}", text(reply).await)
        };
        to.to_str().unwrap().to_owned()
    }

    async fn confirm(&self, path: &str, operation: &str) -> u16 {
        let (_, page) = self.get(path, MANAGER).await;
        let form = page
            .split_once(&format!(r#"action="{path}/{operation}""#))
            .unwrap_or_else(|| panic!("no {operation} in {page}"))
            .1;
        let mut body = format!("_csrf={}", page_value(form, "_csrf"));
        if operation != "stop" {
            body.push_str(&format!("&plan={}", page_value(form, "plan")));
        }
        if operation.starts_with("delete") {
            body.push_str(&format!("&confirm={}", path.rsplit_once('/').unwrap().1));
        }
        let path = format!("{path}/{operation}");
        let kind = "application/x-www-form-urlencoded";
        let reply = self.send("POST", &path, MANAGER, kind, body).await;
        reply.status().as_u16()
    }

    /// The work of one Server until it finds nothing more to do.
    async fn work(&self, state: &Arc<AppState>) {
        let mut asking = JoinSet::new();
        for _ in 0..10 {
            turn(state, self.pool(), 2, &mut asking).await.unwrap();
            if asking.is_empty() {
                return;
            }
            while let Some(ended) = asking.join_next().await {
                ended.unwrap();
            }
        }
        panic!("the work does not end");
    }

    async fn result(&self, path: &str) -> Value {
        let id = path.rsplit_once('/').unwrap().1;
        let (status, body) = self.get(&format!("/v1/evaluations/{id}"), MANAGER).await;
        assert_eq!(status, 200, "{body}");
        serde_json::from_str(&body).unwrap()
    }

    /// The tables with a row that contains the mark anywhere.
    async fn tables_with(&self, mark: &str) -> Vec<String> {
        let tables: Vec<String> = sqlx::query_scalar(
            "SELECT table_name::text FROM information_schema.tables
              WHERE table_schema = 'public' AND table_type = 'BASE TABLE' ORDER BY 1",
        )
        .fetch_all(self.pool())
        .await
        .unwrap();
        assert!(tables.len() > 50);
        let mut found = vec![];
        for table in tables {
            let query =
                format!(r#"SELECT EXISTS (SELECT FROM "{table}" t WHERE strpos(t::text, $1) > 0)"#);
            if sqlx::query_scalar(&query)
                .bind(mark)
                .fetch_one(self.pool())
                .await
                .unwrap()
            {
                found.push(table);
            }
        }
        found
    }
}

async fn text(reply: Response<Body>) -> String {
    let bytes = to_bytes(reply.into_body(), 1 << 24).await.unwrap();
    String::from_utf8(bytes.to_vec()).unwrap()
}

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);
impl std::io::Write for Log {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn a_run_grades_answers_and_its_keys_stay_in_one_table() {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        return;
    };
    let _alone = ALONE.lock().await;
    let log = Log::default();
    let sink = log.clone();
    let _guard = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .with_ansi(false)
            .with_max_level(tracing::Level::TRACE)
            .with_writer(move || sink.clone())
            .finish(),
    );
    let s = Setup::new(url).await;
    // Other tests store the shared mark in tables of this database.
    let mark = format!("zqkey{}", uuid::Uuid::new_v4().simple());
    let mark = mark.as_str();

    // A file that is not a question set is refused without a word of it.
    for file in [
        format!("{{\"{mark}\":"),
        json!({"schema_version":1,"cases":[{"id":"a","ask":"b","split":"c",
            "expect":{"exact_answers":mark}}]})
        .to_string(),
    ] {
        let reply = s.upload(&file, true).await;
        assert_eq!(reply.status(), 422);
        assert!(!text(reply).await.contains(mark));
    }

    let path = s.stored(&questions(mark), true).await;
    let reply = s
        .send("GET", &path, MANAGER, "text/plain", String::new())
        .await;
    assert_eq!(reply.headers()[CACHE_CONTROL], "no-store");
    let page = text(reply).await;
    // 2 questions, each with 4 logical calls of 3 attempts.
    assert!(page.contains("up to 24 model calls"), "{page}");
    assert!(page.contains(mark), "a starter sees what was uploaded");
    s.work(&s.state).await;
    assert!(s.f.take_prompts().is_empty(), "nothing starts by itself");
    assert_eq!(s.tables_with(mark).await, ["evaluation_keys"]);

    assert_eq!(s.confirm(&path, "start").await, 303);
    s.work(&s.state).await;
    let prompts = s.f.take_prompts();
    assert_eq!(prompts.len(), 2);
    let result = s.result(&path).await;
    assert_eq!(result["evaluation"]["state"], "finished", "{result}");
    assert_eq!(result["evaluation"]["passed"], 1);
    assert_eq!(result["evaluation"]["failed"], 1);
    assert_eq!(result["result"]["valid_frozen"], true, "{result}");
    let correct = &result["result"]["measures"]["answer_correctness"];
    assert_eq!(correct["numerator"], 1);
    assert_eq!(correct["denominator"], 2);
    for row in result["rows"].as_array().unwrap() {
        assert_eq!(row["answer"], ANSWER);
        assert_eq!(row["evidence"][0]["source_path"], "alpha.txt");
    }
    assert_eq!(result["rows"][0]["score"]["outcome"], "passed");
    assert_eq!(result["rows"][1]["score"]["outcome"], "failed");

    // The keys are gone with the last answer, and were nowhere else.
    assert!(s.tables_with(mark).await.is_empty());
    assert!(!prompts.iter().any(|p| p.contains(mark)));
    assert!(!result.to_string().contains(mark));
    assert!(!s.get(&path, MANAGER).await.1.contains(mark));
    let logged = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
    assert!(!logged.is_empty() && !logged.contains(mark));

    // The same checks find a key that is put in a wrong place.
    let mut file = questions(mark);
    file["cases"][0]["ask"] = json!(format!("orchid nebula {mark}"));
    let path = s.stored(&file, true).await;
    s.confirm(&path, "start").await;
    s.work(&s.state).await;
    assert!(s.f.take_prompts().iter().any(|p| p.contains(mark)));
    let found = s.tables_with(mark).await;
    for table in ["session_turns", "evaluation_questions"] {
        assert!(found.iter().any(|t| t == table), "{found:?}");
    }
}

#[tokio::test]
async fn a_served_question_file_makes_the_result_invalid() {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        return;
    };
    let _alone = ALONE.lock().await;
    let s = Setup::new(url).await;
    let file = questions(MARK).to_string();
    indexed(&s.state, &s.f.tenant, "alpha", 0, file.as_bytes()).await;
    // The same bytes are already a source.
    let reply = s.upload(&file, false).await;
    assert_eq!(reply.status(), 422);
    assert!(text(reply).await.contains("already a source"));
    // Another form of the same questions is found when it is served.
    let pretty: Value = serde_json::from_str(&file).unwrap();
    let pretty = serde_json::to_string_pretty(&pretty).unwrap();
    let reply = s.upload(&pretty, false).await;
    let path = reply.headers()["location"].to_str().unwrap().to_owned();
    s.confirm(&path, "start").await;
    s.work(&s.state).await;
    let result = s.result(&path).await;
    assert_eq!(result["evaluation"]["state"], "finished", "{result}");
    assert_eq!(result["evaluation"]["stop"], rules::KEY_SERVED);
    assert_eq!(result["result"]["valid_frozen"], false);
    assert_eq!(result["result"]["exit_code"], 1);
    // The keys stayed, because this run was started without their deletion.
    assert!(s.get(&path, MANAGER).await.1.contains(MARK));
    assert_eq!(s.confirm(&path, "delete-keys").await, 303);
    assert!(!s.get(&path, MANAGER).await.1.contains(MARK));
    assert_eq!(s.confirm(&path, "delete").await, 303);
    assert_eq!(s.get(&path, MANAGER).await.0, 404);
}

#[tokio::test]
async fn a_lost_right_stops_the_run_and_a_sent_question_is_never_repeated() {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        return;
    };
    let _alone = ALONE.lock().await;
    let s = Setup::new(url.clone()).await;
    let path = s.stored(&questions(MARK), true).await;
    let id = path.rsplit_once('/').unwrap().1.to_owned();

    // Only the management role of this tenant reads results.
    let api = format!("/v1/evaluations/{id}");
    assert_eq!(s.get(&api, READER).await.0, 403);
    assert_eq!(s.get(&api, "elsewhere").await.0, 404);
    assert_eq!(s.get("/v1/evaluations", READER).await.0, 403);

    // A Server whose configuration no longer has the starter's credential.
    s.confirm(&path, "start").await;
    let changed = Setup::server(&url, &s.f, "another-manager").await;
    s.work(&changed).await;
    let result = s.result(&path).await;
    assert_eq!(result["evaluation"]["state"], "stopped", "{result}");
    let reason = result["evaluation"]["stop"].as_str().unwrap();
    assert!(reason.contains("no longer has the rights"), "{reason}");
    assert!(s.f.take_prompts().is_empty());

    // The first question was sent by a Server that then disappeared.
    s.confirm(&path, "start").await;
    let lost = store::take(s.pool()).await.unwrap().unwrap();
    assert_eq!(lost.ordinal, 0);
    assert!(lost.mark(s.pool(), "session-of-nobody").await.unwrap());
    sqlx::query(
        "UPDATE evaluation_questions SET lease_until = now() - interval '1 second'
          WHERE tenant_id = $1 AND state = 'asked'",
    )
    .bind(&s.f.tenant)
    .execute(s.pool())
    .await
    .unwrap();
    s.work(&s.state).await;
    assert_eq!(s.f.take_prompts().len(), 1, "only the second question");
    let result = s.result(&path).await;
    assert_eq!(result["rows"][0]["status"], "interrupted", "{result}");
    assert_eq!(result["rows"][1]["status"], "completed");
    assert_eq!(result["evaluation"]["state"], "finished");
    assert_eq!(result["result"]["valid_frozen"], false);
    // The late Server can no longer record an outcome.
    let late = lost.record(s.pool(), &json!({}), &json!([]), None).await;
    assert!(!late.unwrap());
}

#[tokio::test]
async fn a_question_sent_while_another_server_waits_for_it_is_not_taken() {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        return;
    };
    let _alone = ALONE.lock().await;
    let s = Setup::new(url).await;
    let path = s.stored(&questions(MARK), true).await;
    let id = path.rsplit_once('/').unwrap().1;
    s.confirm(&path, "start").await;
    let q = store::take(s.pool()).await.unwrap().unwrap();
    // Its lease ends, and before the next Server has the row it is sent.
    let set = "UPDATE evaluation_questions SET state = $3, lease_until = now() + $4::interval
                WHERE tenant_id = $1 AND run_id = $2 AND ordinal = 0";
    let change = |state: &'static str, lease: &'static str| {
        sqlx::query(set)
            .bind(q.tenant_id.clone())
            .bind(id.to_owned())
            .bind(state)
            .bind(lease)
    };
    change("taken", "-1 second")
        .execute(s.pool())
        .await
        .unwrap();
    let mut sending = s.pool().begin().await.unwrap();
    change("asked", "1 minute")
        .execute(&mut *sending)
        .await
        .unwrap();
    let pool = s.pool().clone();
    let next = tokio::spawn(async move { store::take(&pool).await });
    sleep(Duration::from_secs(1)).await;
    assert!(!next.is_finished(), "it waits for the row");
    sending.commit().await.unwrap();
    assert!(next.await.unwrap().unwrap().is_none());

    // The reason to stop comes with the outcome, and a run with a question
    // under way is not deleted.
    let tenant = &q.tenant_id;
    store::stop(s.pool(), tenant, id, "by an operator", false)
        .await
        .unwrap();
    assert!(!store::delete(s.pool(), tenant, id).await.unwrap());
    let reason = Some((rules::KEY_SERVED, true));
    let recorded = q.record(s.pool(), &json!({}), &json!([]), reason).await;
    assert!(recorded.unwrap());
    let run = store::run(s.pool(), tenant, id).await.unwrap();
    assert_eq!(
        (run.state.as_str(), run.stop.as_str()),
        ("ending", rules::KEY_SERVED)
    );
}

#[tokio::test]
async fn a_run_without_a_result_waits_behind_the_others() {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        return;
    };
    let _alone = ALONE.lock().await;
    let s = Setup::new(url).await;
    let path = s.stored(&questions(MARK), true).await;
    let id = path.rsplit_once('/').unwrap().1.to_owned();
    sqlx::query("UPDATE evaluation_runs SET state = 'ending' WHERE tenant_id = $1 AND id = $2")
        .bind(&s.f.tenant)
        .bind(&id)
        .execute(s.pool())
        .await
        .unwrap();
    let run = (s.f.tenant.clone(), id);
    assert!(store::complete(s.pool()).await.unwrap().contains(&run));
    store::put_off(s.pool(), &run.0, &run.1, store::LEASE)
        .await
        .unwrap();
    assert!(!store::complete(s.pool()).await.unwrap().contains(&run));
}

#[test]
fn only_the_store_module_names_the_key_table() {
    fn read(dir: &std::path::Path, found: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                read(&path, found);
            } else if path.extension().is_some_and(|e| e == "rs" || e == "sql")
                && std::fs::read_to_string(&path)
                    .unwrap()
                    .contains("evaluation_keys")
            {
                let name = path.to_string_lossy().replace('\\', "/");
                found.push(name.rsplit_once("/../").unwrap().1.to_owned());
            }
        }
    }
    let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut found = vec![];
    for entry in std::fs::read_dir(crates).unwrap() {
        let src = entry.unwrap().path();
        for part in ["src", "migrations"] {
            if src.join(part).is_dir() {
                read(&src.join(part), &mut found);
            }
        }
    }
    found.sort();
    found.retain(|name| !name.ends_with("evaluations/tests.rs"));
    assert_eq!(
        found,
        [
            "munarium-store-pg/migrations/0170_evaluations.sql",
            "munarium-store-pg/src/evaluations.rs"
        ]
    );
}
