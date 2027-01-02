// SPDX-License-Identifier: Apache-2.0
//! A Server role that does not own the database, with the owner's address in
//! MUNARIUM_DATABASE_DIRECT_URL. At the same host, port and database there is
//! no pooler. Under another host name Server takes it that there is one. Work
//! that changes tables uses the owner's address in both cases.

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
    let mut server = Server::start(requests.as_str(), Some(elsewhere.as_str()));
    let refusal = server.refusal();
    for expected in ["plan_cache_mode", "write the same host, port and database"] {
        assert!(refusal.contains(expected), "{refusal}");
    }

    // The same endpoint: no pooler, and the owner's work is done.
    let server = Server::start(requests.as_str(), Some(owner.as_str()));
    // The pool of 10, the heartbeat, the run leases, and for the work on the
    // tables two background tasks and the owner's daily sweep.
    server.says("can open 15 primary connections");
    server.says("new collections cannot be created");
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

    // New partitions are due: the ledger is near the top of its range, and the
    // audit has no ranges ahead. Without a pooler first.
    make_due(&mut db, 9_000_000).await;
    let mut server = Server::start(requests.as_str(), Some(owner.as_str()));
    added(&mut db, &mut server, 3).await;
    drop(server);

    // Through the other name again, now with the two values on the role.
    sqlx::raw_sql(&format!(
        "ALTER ROLE {role} SET idle_in_transaction_session_timeout = '60s';
         ALTER ROLE {role} SET plan_cache_mode = 'force_custom_plan'"
    ))
    .execute(&mut db)
    .await
    .unwrap();
    make_due(&mut db, 19_000_000).await;
    let mut server = Server::start(requests.as_str(), Some(elsewhere.as_str()));
    added(&mut db, &mut server, 4).await;
    drop(server);

    // Without the owner's address, Server says early what to set. The role may
    // create tables here, which the start needs without that address.
    sqlx::raw_sql(&format!("GRANT CREATE ON SCHEMA public TO {role}"))
        .execute(&mut db)
        .await
        .unwrap();
    let server = Server::start(requests.as_str(), None);
    server.says("can open 14 primary connections");
    server.says("set MUNARIUM_DATABASE_DIRECT_URL with the role");
}

async fn make_due(db: &mut PgConnection, ledger: i64) {
    sqlx::raw_sql(&format!(
        "INSERT INTO ledger_events (tenant_seq, tenant_id, version_id, seq, event_type, body)
           OVERRIDING SYSTEM VALUE VALUES ({ledger}, 'test', 'test', 1, 'test', '{{}}');
         DO $$ DECLARE r record; BEGIN
           FOR r IN SELECT relation_name FROM interaction_ranges
                    WHERE lower_at > clock_timestamp() + interval '1 day' LOOP
             EXECUTE format('ALTER TABLE interactions DETACH PARTITION %I', r.relation_name);
             EXECUTE format('DROP TABLE %I', r.relation_name);
             DELETE FROM interaction_ranges WHERE relation_name = r.relation_name;
           END LOOP;
         END $$"
    ))
    .execute(db)
    .await
    .unwrap();
}

/// Waits for the partitions of the ledger, `ledger` of them with the default
/// one, and for the audit ranges of the week ahead.
async fn added(db: &mut PgConnection, server: &mut Server, ledger: i64) {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let (parts, ahead): (i64, bool) = sqlx::query_as(
            "SELECT (SELECT count(*) FROM pg_inherits WHERE inhparent = 'ledger_events'::regclass),
                    (SELECT max(upper_at) > clock_timestamp() + interval '6 days'
                       FROM interaction_ranges)",
        )
        .fetch_one(&mut *db)
        .await
        .unwrap();
        if parts == ledger && ahead {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "ledger partitions: {parts}, audit ranges ahead: {ahead}
{}",
            server.log()
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

struct Server {
    child: Child,
    lines: mpsc::Receiver<String>,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Server {
    fn start(url: &str, direct: Option<&str>) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_munarium-server"));
        for (key, _) in std::env::vars() {
            if key.starts_with("MUNARIUM_") {
                command.env_remove(key);
            }
        }
        if let Some(direct) = direct {
            command.env("MUNARIUM_DATABASE_DIRECT_URL", direct);
        }
        let mut child = command
            .env("MUNARIUM_STORE", "postgres")
            .env("MUNARIUM_DATABASE_URL", url)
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
        let stdout = child.stdout.take().unwrap();
        let (tx, lines) = mpsc::channel();
        // Reads to the end, so that a full pipe never stops the Server.
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                let _ = tx.send(line);
            }
        });
        Self { child, lines }
    }

    /// Waits for a line of the log.
    fn says(&self, text: &str) {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let Ok(line) = self.lines.recv_timeout(left) else {
                panic!("Server did not say {text}");
            };
            if line.contains(text) {
                return;
            }
        }
    }

    /// Stops the Server and gives what it warned of.
    fn log(&mut self) -> String {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let mut log: String = self
            .lines
            .iter()
            .filter(|line| line.contains("WARN") || line.contains("ERROR"))
            .collect::<Vec<_>>()
            .join("\n");
        if let Some(mut error) = self.child.stderr.take() {
            let _ = error.read_to_string(&mut log);
        }
        log
    }

    /// The error output of a Server that does not start.
    fn refusal(&mut self) -> String {
        let deadline = Instant::now() + Duration::from_secs(60);
        while self.child.try_wait().unwrap().is_none() {
            assert!(Instant::now() < deadline, "Server started");
            std::thread::sleep(Duration::from_millis(100));
        }
        let mut refusal = String::new();
        self.child
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut refusal)
            .unwrap();
        refusal
    }
}
