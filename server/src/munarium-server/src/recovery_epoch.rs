// SPDX-License-Identifier: Apache-2.0
//! Installation-wide recovery witness. Only the offline operator command
//! changes it. The outside copy must live beyond the restored database.
use crate::config::StoreKind;
use munarium_store_pg::installation;
use sqlx::PgConnection;
use uuid::Uuid;

pub(crate) use installation::Witness;

pub(crate) enum Installation {
    Memory(Uuid),
    Postgres(Option<Witness>),
}

fn parse(text: &str) -> Option<Witness> {
    let (id, epoch) = text.split_once(':')?;
    let epoch = epoch.parse::<i64>().ok()?;
    (epoch >= 0).then_some((id.parse().ok()?, epoch))
}

impl Installation {
    pub(crate) fn startup(store: StoreKind) -> Self {
        match store {
            StoreKind::Memory => Self::Memory(Uuid::new_v4()),
            StoreKind::Postgres => Self::Postgres(parse(&crate::settings::RECOVERY_WITNESS.text())),
        }
    }
}

enum Command {
    Show,
    Advance(Witness),
    Clone(Uuid),
}

impl Command {
    fn parse(args: &[String]) -> Option<Self> {
        match args {
            [cmd] if cmd == "show" => Some(Self::Show),
            [cmd, previous] if cmd == "advance" => parse(previous).map(Self::Advance),
            [cmd, id] if cmd == "clone" => id.parse().ok().map(Self::Clone),
            _ => None,
        }
    }

    async fn execute(&self, conn: &mut PgConnection) -> munarium_core::Result<Witness> {
        match *self {
            Self::Show => installation::show(conn).await,
            Self::Advance((id, previous)) => installation::advance(conn, id, previous).await,
            Self::Clone(id) => installation::separate(conn, id).await,
        }
    }
}

pub(crate) async fn run(args: &[String]) -> i32 {
    let Some(command) = Command::parse(args) else {
        eprintln!("usage: recovery-epoch show | advance UUID:LAST_EPOCH | clone UUID");
        return 2;
    };
    let url = crate::settings::direct_database_url()
        .unwrap_or_else(|| crate::settings::DATABASE_URL.text());
    if crate::settings::STORE.text() != "postgres"
        || url == crate::settings::UNSET
        || url.trim().is_empty()
    {
        eprintln!("recovery-epoch requires PostgreSQL");
        return 2;
    }
    let Ok(mut conn) = <PgConnection as sqlx::Connection>::connect(&url).await else {
        eprintln!("recovery-epoch: database unavailable");
        return 1;
    };
    match command.execute(&mut conn).await {
        Ok((id, epoch)) => {
            println!("{id}:{epoch}");
            0
        }
        Err(_) => {
            eprintln!("recovery-epoch failed. Check migration 0106, the installation UUID and the stored epoch before retrying.");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_external_evidence_never_confirms_a_restore() {
        let id = Uuid::new_v4();
        assert_eq!(parse(&format!("{id}:3")), Some((id, 3)));
        for text in [
            "",
            "unknown:3",
            "3",
            &format!("{id}:-1"),
            &format!("{id}:4:5"),
        ] {
            assert_eq!(parse(text), None);
        }
        assert!(Command::parse(&["set".into(), "0".into()]).is_none());
    }

    #[tokio::test]
    #[cfg_attr(not(munarium_test_database), ignore = "requires PostgreSQL")]
    async fn operator_commands_bind_identity_and_advance_above_both_epochs() {
        use sqlx::Connection;
        let url = std::env::var("MUNARIUM_TEST_DATABASE_URL").unwrap();
        let mut conn = PgConnection::connect(&url).await.unwrap();
        let mut tx = conn.begin().await.unwrap();
        // Exercise the actual migration and commands in an isolated schema.
        let schema = format!("test_{}", Uuid::new_v4().simple());
        sqlx::query(&format!("CREATE SCHEMA {schema}"))
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query(&format!("SET LOCAL search_path TO {schema}"))
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::raw_sql(include_str!(
            "../../munarium-store-pg/migrations/0106_server_installation.sql"
        ))
        .execute(&mut *tx)
        .await
        .unwrap();
        let (id, epoch) = Command::Show.execute(&mut tx).await.unwrap();
        assert_eq!(epoch, 0);
        assert!(!id.is_nil());
        assert!(Command::Advance((Uuid::new_v4(), 99))
            .execute(&mut tx)
            .await
            .is_err());
        assert_eq!(Command::Show.execute(&mut tx).await.unwrap(), (id, 0));
        assert_eq!(
            Command::Advance((id, 17)).execute(&mut tx).await.unwrap(),
            (id, 18)
        );
        assert_eq!(
            Command::Advance((id, 1)).execute(&mut tx).await.unwrap(),
            (id, 19)
        );
        let copy = Command::Clone(id).execute(&mut tx).await.unwrap();
        assert_ne!(copy.0, id);
        assert_eq!(copy.1, 0);
        assert!(Command::Clone(id).execute(&mut tx).await.is_err());
        assert_eq!(Command::Show.execute(&mut tx).await.unwrap(), copy);
        tx.rollback().await.unwrap();
    }
}
