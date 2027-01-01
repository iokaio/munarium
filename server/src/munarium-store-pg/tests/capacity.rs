// SPDX-License-Identifier: Apache-2.0
//! What the database permits is read from the server and from the role.
use munarium_store_pg::capacity::permitted_connections;
use sqlx::{postgres::PgConnectOptions, Connection, PgConnection};

#[tokio::test]
async fn a_limit_of_the_role_is_found() {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        eprintln!("UNAVAILABLE: requires MUNARIUM_TEST_DATABASE_URL");
        return;
    };
    let mut admin = PgConnection::connect(&url).await.unwrap();
    let all: i32 = sqlx::query_scalar("SELECT current_setting('max_connections')::int")
        .fetch_one(&mut admin)
        .await
        .unwrap();
    let permitted = permitted_connections(&url).await.unwrap();
    assert!(
        permitted > 2 && permitted < all as u32,
        "{permitted} of {all}"
    );

    let role = format!("capacity_{}", uuid::Uuid::new_v4().simple());
    let create = format!("CREATE ROLE {role} LOGIN PASSWORD '{role}' CONNECTION LIMIT 5");
    sqlx::raw_sql(&create).execute(&mut admin).await.unwrap();
    let at: PgConnectOptions = url.parse().unwrap();
    let limited = format!(
        "postgres://{role}:{role}@{}:{}/{}",
        at.get_host(),
        at.get_port(),
        at.get_database().unwrap()
    );
    let read = permitted_connections(&limited).await;
    let drop = format!("DROP ROLE {role}");
    sqlx::raw_sql(&drop).execute(&mut admin).await.unwrap();
    assert_eq!(read.unwrap(), 5);
}
