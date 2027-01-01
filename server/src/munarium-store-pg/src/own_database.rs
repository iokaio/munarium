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
        let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
            eprintln!("unavailable: isolated PostgreSQL not configured");
            return None;
        };
        let name = format!("own_{}", uuid::Uuid::new_v4().simple());
        let own = format!("{}/{name}", url.rsplit_once('/').unwrap().0);
        let database = Self { url, name };
        database.run("CREATE DATABASE").await;
        let store = PgStore::connect(&own, DEFAULT_TENANT).await.unwrap();
        Some((database, store))
    }

    async fn run(&self, statement: &str) {
        let mut admin = sqlx::PgConnection::connect(&self.url).await.unwrap();
        sqlx::query(&format!("{statement} {}", self.name))
            .execute(&mut admin)
            .await
            .unwrap();
    }

    pub(crate) async fn drop(self, store: PgStore) {
        store.pool.close().await;
        self.run("DROP DATABASE").await;
    }
}
