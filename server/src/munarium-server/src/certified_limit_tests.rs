// SPDX-License-Identifier: Apache-2.0
use super::*;
use crate::certified::{Pins, Question};
use std::sync::Mutex;

#[derive(Default, Clone)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Capture {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Capture {
    fn start() -> (Self, tracing::subscriber::DefaultGuard) {
        let log = Self::default();
        let writer = log.clone();
        let subscriber = tracing_subscriber::fmt()
            .json()
            .without_time()
            .with_max_level(tracing::Level::WARN)
            .with_writer(move || writer.clone())
            .finish();
        (log, tracing::subscriber::set_default(subscriber))
    }

    fn skips(&self) -> Vec<Value> {
        let bytes = self.0.lock().unwrap();
        String::from_utf8_lossy(&bytes)
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap()["fields"].clone())
            .filter(|fields| fields["event.name"] == "server.certification.skipped")
            .collect()
    }
}

fn event(f: &Fixture, limit: &str, session: &str) -> Value {
    // Exact fields prevent a later addition of the question, reply, passages or sizes.
    json!({
        "event.name": "server.certification.skipped",
        "tenant_id": f.tenant,
        "session_id": session,
        "limit": limit,
        "message": "certification candidate skipped"
    })
}

#[tokio::test]
async fn certified_record_limit_logs_only_skips_and_keeps_the_answer() {
    database!(url);
    let f = Fixture::with_capacity(url, false, Some(1)).await;
    let (log, _guard) = Capture::start();
    let ordinary = f.ordinary_bytes().await;
    f.enable().await;
    assert_eq!(ordinary, f.ordinary_bytes().await);
    assert_eq!(f.list().await["items"].as_array().unwrap().len(), 1);
    assert!(log.skips().is_empty());

    assert_eq!(ordinary, f.ordinary_bytes().await);
    let id = f.session("pat").await;
    let turn = f.turn(&id, "pat", QUESTION).await;
    assert_eq!(turn["completion"]["text"], TEXT);
    assert!(turn["completion"].get("certification").is_none());
    assert_eq!(f.list().await["items"].as_array().unwrap().len(), 1);
    assert!(!crate::metrics::render(&f.state)
        .lines()
        .any(|line| line.starts_with("munarium_certified_answers_total{")));
    assert_eq!(
        log.skips(),
        [
            event(&f, "certified.records", ""),
            event(&f, "certified.records", &id)
        ]
    );
}

#[tokio::test]
async fn certified_byte_limit_logs_only_above_the_boundary() {
    database!(url);
    let f = Fixture::new(url).await;
    f.enable().await;
    let (log, _guard) = Capture::start();
    f.ordinary_bytes().await;
    let mut contents: Value =
        sqlx::query_scalar("SELECT contents FROM certified_answers WHERE tenant_id=$1")
            .bind(&f.tenant)
            .fetch_one(f.state.pg_pool().unwrap())
            .await
            .unwrap();
    let access = munarium_access::AccessCtx::unrestricted("pat", &f.tenant);
    let collection = crate::governance_api::collection(&f.state, &f.tenant, "manuals")
        .await
        .unwrap();
    let q = Question::prepare(&f.state, &access, QUESTION, None, &[collection], None)
        .await
        .unwrap();
    q.save(&f.state, &access, Value::Null, Pins::default())
        .await
        .unwrap();

    // Reuse a real answer's pins and snapshot. Only the encoded reply length varies.
    contents["reply"]["padding"] = json!("");
    let base = contents.to_string().len();
    for bytes in [2_097_152, 2_097_153] {
        contents["reply"]["padding"] = json!("x".repeat(bytes - base));
        assert_eq!(contents.to_string().len(), bytes);
        let pins = serde_json::from_value(contents["pins"].clone()).unwrap();
        q.save(&f.state, &access, contents["reply"].clone(), pins)
            .await
            .unwrap();
        assert_eq!(f.list().await["items"].as_array().unwrap().len(), 2);
        if bytes == 2_097_152 {
            let rebuilt: Value = sqlx::query_scalar(
                "SELECT contents FROM certified_answers WHERE tenant_id=$1 ORDER BY id DESC LIMIT 1"
            ).bind(&f.tenant).fetch_one(f.state.pg_pool().unwrap()).await.unwrap();
            assert_eq!(rebuilt.to_string().len(), bytes);
            assert!(rebuilt == contents, "capture changed the snapshot or pins");
            assert!(log.skips().is_empty());
        }
    }
    assert_eq!(log.skips(), [event(&f, "certified.answer_bytes", "")]);
}
