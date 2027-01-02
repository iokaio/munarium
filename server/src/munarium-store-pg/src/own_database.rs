// SPDX-License-Identifier: Apache-2.0
//! An own database for tests that change what all rows of a table must be.
use crate::{PgStore, DEFAULT_TENANT};
use sqlx::Connection;

pub(crate) struct Database {
    url: String,
    name: String,
}

impl Database {
    pub(crate) async fn create() -> Option<(Self, PgStore)> {
        Self::create_as("").await
    }

    /// With a sort order of its own.
    pub(crate) async fn create_as(order: &str) -> Option<(Self, PgStore)> {
        let (database, own) = Self::empty(order).await?;
        let store = PgStore::connect(&own, DEFAULT_TENANT).await.unwrap();
        Some((database, store))
    }

    /// Without a table. Returns its URL.
    pub(crate) async fn empty(order: &str) -> Option<(Self, String)> {
        let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
            eprintln!("unavailable: isolated PostgreSQL not configured");
            return None;
        };
        let name = format!("own_{}", uuid::Uuid::new_v4().simple());
        let own = format!("{}/{name}", url.rsplit_once('/').unwrap().0);
        let database = Self { url, name };
        let template = if order.is_empty() {
            ""
        } else {
            "TEMPLATE template0"
        };
        database
            .run("CREATE DATABASE", &format!("{template} {order}"))
            .await;
        Some((database, own))
    }

    async fn run(&self, statement: &str, options: &str) {
        let mut admin = sqlx::PgConnection::connect(&self.url).await.unwrap();
        sqlx::query(&format!("{statement} {} {options}", self.name))
            .execute(&mut admin)
            .await
            .unwrap();
    }

    pub(crate) async fn drop(self, store: PgStore) {
        store.pool.close().await;
        // The pool can still be opening a connection when it is closed.
        self.run("DROP DATABASE", "WITH (FORCE)").await;
    }
}
