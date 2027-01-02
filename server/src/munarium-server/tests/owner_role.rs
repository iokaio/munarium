// SPDX-License-Identifier: Apache-2.0
//! A Server role that does not own the database, with the owner's address in
//! MUNARIUM_DATABASE_DIRECT_URL. At the same host, port and database there is
//! no pooler. Under another host name Server takes it that there is one.

use sqlx::{Connection, PgConnection};
use std::io::{BufRead, BufReader, Read};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

#[tokio::test]
#[cfg_attr(not(munarium_test_database), ignore = "requires PostgreSQL")]
async fn the_owners_address_at_the_same_endpoint_is_not_a_pooler() {
    let Ok(base) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        return;
    };
    let name = format!("owner_role_{}", uuid::Uuid::new_v4().simple());
    let role = format!("{name}_app");
    let mut admin = PgConnection::connect(&base).await.unwrap();
    for sql in [
        format!("CREATE DATABASE {name}"),
        format!("CREATE ROLE {role} LOGIN PASSWORD 'throwaway'"),
    ] {
        sqlx::query(&sql).execute(&mut admin).await.unwrap();
    }
    let checked = check(base, name.clone(), role.clone());
    let result = tokio::task::LocalSet::new()
        .run_until(async { tokio::task::spawn_local(checked).await })
        .await;
    for sql in [
        format!("DROP DATABASE {name} WITH (FORCE)"),
        format!("DROP ROLE {role}"),
    ] {
        sqlx::query(&sql).execute(&mut admin).await.unwrap();
    }
    result.unwrap();
}

async fn check(base: String, database: String, role: String) {
    let mut owner = reqwest::Url::parse(&base).unwrap();
    owner.set_path(&database);
    let mut requests = owner.clone();
    requests.set_username(&role).unwrap();
    requests.set_password(Some("throwaway")).unwrap();
    let mut elsewhere = owner.clone();
    let host = if owner.host_str() == Some("localhost") {
        "127.0.0.1"
    } else {
        "localhost"
    };
    elsewhere.set_host(Some(host)).unwrap();

    let mut db = PgConnection::connect(owner.as_str()).await.unwrap();
    sqlx::raw_sql(&format!(
        "ALTER DEFAULT PRIVILEGES IN SCHEMA public
           GRANT SELECT, INSERT, UPDATE, DELETE, TRUNCATE ON TABLES TO {role};
         ALTER DEFAULT PRIVILEGES IN SCHEMA public GRANT ALL ON SEQUENCES TO {role}"
    ))
    .execute(&mut db)
    .await
    .unwrap();

    // Another name for the same PostgreSQL: a pooler, and the role lacks its values.
    let mut server = Server::start(requests.as_str(), elsewhere.as_str());
    let refusal = server.refusal();
    for expected in ["plan_cache_mode", "write the same host, port and database"] {
        assert!(refusal.contains(expected), "{refusal}");
    }

    // The same endpoint: no pooler, and the owner's work is done.
    let mut server = Server::start(requests.as_str(), owner.as_str());
    server.listening();
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        let (parts, turns, users): (i64, String, Vec<String>) = sqlx::query_as(
            "SELECT (SELECT count(*) FROM pg_inherits WHERE inhparent = 'claims'::regclass),
                    (SELECT relkind::text FROM pg_class WHERE oid = 'session_turns'::regclass),
                    ARRAY(SELECT DISTINCT usename::text FROM pg_stat_activity
                          WHERE datname = current_database() AND pid <> pg_backend_pid()
                            AND backend_type = 'client backend')",
        )
        .fetch_one(&mut db)
        .await
        .unwrap();
        // The owner's connections are gone after its work; the pool is the role's.
        if parts > 1 && turns == "p" && users == [role.clone()] {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "claims in {parts} parts, session_turns of kind {turns}, sessions of {users:?}"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    drop(server);

    // Through the other name again, now with the two values on the role.
    sqlx::raw_sql(&format!(
        "ALTER ROLE {role} SET idle_in_transaction_session_timeout = '60s';
         ALTER ROLE {role} SET plan_cache_mode = 'force_custom_plan'"
    ))
    .execute(&mut db)
    .await
    .unwrap();
    Server::start(requests.as_str(), elsewhere.as_str()).listening();
}

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Server {
    fn start(url: &str, direct: &str) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_munarium-server"));
        for (key, _) in std::env::vars() {
            if key.starts_with("MUNARIUM_") {
                command.env_remove(key);
            }
        }
        let child = command
            .env("MUNARIUM_STORE", "postgres")
            .env("MUNARIUM_DATABASE_URL", url)
            .env("MUNARIUM_DATABASE_DIRECT_URL", direct)
            .env("MUNARIUM_AUTH_MODE", "disabled")
            .env("MUNARIUM_TLS", "disabled")
            .env("MUNARIUM_SOURCE_STORE", "pg")
            .env("MUNARIUM_HTTP_ADDR", "127.0.0.1:0")
            .env("MUNARIUM_GRPC_ADDR", "disabled")
            .env("MUNARIUM_OPS_ADDR", "127.0.0.1:0")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        Self(child)
    }

    fn listening(&mut self) {
        let stdout = self.0.stdout.take().unwrap();
        let mut stderr = self.0.stderr.take().unwrap();
        std::thread::spawn(move || std::io::copy(&mut stderr, &mut std::io::sink()));
        let (tx, rx) = mpsc::channel();
        // Reads to the end, so that a full pipe never stops the Server.
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if line.contains("REST plane listening") {
                    let _ = tx.send(());
                }
            }
        });
        assert!(
            rx.recv_timeout(Duration::from_secs(60)).is_ok(),
            "Server did not start"
        );
    }

    /// The error output of a Server that does not start.
    fn refusal(&mut self) -> String {
        let deadline = Instant::now() + Duration::from_secs(60);
        while self.0.try_wait().unwrap().is_none() {
            assert!(Instant::now() < deadline, "Server started");
            std::thread::sleep(Duration::from_millis(100));
        }
        let mut refusal = String::new();
        self.0
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut refusal)
            .unwrap();
        refusal
    }
}
