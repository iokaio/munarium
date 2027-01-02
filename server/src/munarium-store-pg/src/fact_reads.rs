// SPDX-License-Identifier: Apache-2.0
//! Reads that return a part of the facts are resolved in SQL once every stored
//! claim is known to be readable. They give what `resolve_slice` gives for the
//! same claims.
use super::{
    claim_values::{prepare, Check, CLAIM_TYPES, PROVENANCES, STATUSES},
    own_database::Database,
    *,
};

/// Writes a row of the projection with the given number. An append would
/// choose the number itself.
async fn claim(
    store: &PgStore,
    version: &str,
    id: &str,
    seq: i64,
    status: &str,
    scope: Option<&str>,
    supersedes: Option<&str>,
) {
    sqlx::query(
        "INSERT INTO claims (tenant_id, id, version_id, seq, claim_type, subject, key, value,
                             scope_path, status, provenance, supersedes_id)
         VALUES ($1, $7, $2, $3, 'fact', 's', 'k', 'v', $4, $5, 'witnessed', $6)",
    )
    .bind(&store.tenant_id)
    .bind(version)
    .bind(seq)
    .bind(scope)
    .bind(status)
    .bind(supersedes)
    .bind(id)
    .execute(store.pool())
    .await
    .unwrap();
}

#[tokio::test]
async fn a_part_of_the_facts_in_sql_equals_the_resolved_slice() {
    let Some((database, store)) = Database::create().await else {
        return;
    };
    let tenant = &store.tenant_id;
    let root = store.create_version(None, None).await.unwrap();
    let child = store.create_version(Some(&root), None).await.unwrap();
    let sibling = store.create_version(Some(&root), None).await.unwrap();
    let (a, ab) = (Some("a"), Some("a.b"));
    claim(&store, &root, "c1", 1, "accepted", a, None).await;
    claim(&store, &root, "c2", 2, "accepted", ab, None).await;
    claim(&store, &root, "c3", 3, "disputed", ab, Some("c1")).await;
    claim(&store, &child, "c5", 5, "accepted", ab, Some("c2")).await;
    claim(&store, &child, "c6", 6, "accepted", None, None).await;
    claim(&store, &child, "c8", 8, "accepted", Some("ab"), None).await;
    claim(&store, &child, "c10", 10, "disputed", a, Some("c6")).await;
    // Only this branch has replaced number 8.
    claim(&store, &sibling, "c9", 9, "accepted", a, Some("c8")).await;

    let compare = async |version: &str, ready: bool| {
        let chain = store.lineage(version).await.unwrap();
        // All claims of the chain as they are stored.
        let rows = sqlx::query(&format!(
            "SELECT {CLAIM_COLUMNS} FROM claims c
              WHERE tenant_id = $1 AND version_id = ANY($2) ORDER BY id"
        ))
        .bind(tenant)
        .bind(&chain)
        .fetch_all(store.pool())
        .await
        .unwrap();
        let all: Vec<Claim> = rows.iter().map(|r| row_to_claim(r).unwrap()).collect();
        for as_of_seq in [
            None,
            Some(0),
            Some(2),
            Some(4),
            Some(5),
            Some(7),
            Some(u64::MAX),
        ] {
            for statuses in [
                vec![],
                vec![ClaimStatus::Disputed],
                vec![ClaimStatus::Accepted, ClaimStatus::Disputed],
            ] {
                for scope in [
                    None,
                    Some("a"),
                    Some("a.b"),
                    Some("a%"),
                    Some(""),
                    Some("a\0"),
                ] {
                    for limit in [None, Some(0), Some(1), Some(3), Some(usize::MAX)] {
                        let q = FactQuery {
                            scope_prefix: scope.map(String::from),
                            as_of_seq,
                            statuses: statuses.clone(),
                            limit,
                        };
                        let expected = resolve_slice(all.clone(), &q);
                        let read = store.slice_facts(version, &q).await.unwrap();
                        assert_eq!(read, expected, "{q:?}");
                        let mut db = store.pool.acquire().await.unwrap();
                        let in_sql = (scope.is_some() || limit.is_some()) && scope != Some("a\0");
                        for (last, beyond) in [(Seq::MAX, Seq::MAX), (3, 10), (7, 5), (0, 8)] {
                            let ends = [last, beyond];
                            let chain: Vec<_> = chain.iter().cloned().zip(ends).collect();
                            let mut seen = all.clone();
                            seen.retain(|c| {
                                chain
                                    .iter()
                                    .any(|(id, last)| *id == c.version_id && c.seq <= *last)
                            });
                            let expected = resolve_slice(seen, &q);
                            let read = facts_up_to(&mut db, tenant, "claims", &chain, &q, None)
                                .await
                                .unwrap();
                            let answers = ready || !in_sql;
                            assert_eq!(read, answers.then_some(expected), "{chain:?} {q:?}");
                        }
                    }
                }
            }
        }
    };
    let newest = async |version: &str| -> Vec<Seq> {
        let q = FactQuery {
            limit: Some(3),
            ..Default::default()
        };
        let facts = store.slice_facts(version, &q).await.unwrap();
        facts.iter().map(|c| c.seq).collect()
    };
    compare(&child, false).await;
    assert_eq!(prepare(store.pool(), None).await.unwrap(), Check::Done);
    compare(&child, true).await;
    compare(&sibling, true).await;
    assert_eq!(newest(&child).await, [5, 8]);

    // A later write on the parent gets a number below the head of the child.
    claim(&store, &root, "c4", 4, "accepted", a, None).await;
    claim(&store, &root, "c7", 7, "accepted", ab, Some("c5")).await;
    compare(&child, true).await;
    assert_eq!(newest(&child).await, [4, 7, 8]);
    // Rows of older Servers can have one number in the parent and in the child.
    claim(&store, &root, "b8", 8, "accepted", a, None).await;
    compare(&child, true).await;
    assert_eq!(newest(&child).await, [7, 8, 8]);
    let other = store.with_tenant("other");
    assert!(other
        .slice_facts(&child, &FactQuery::default())
        .await
        .is_err());
    database.drop(store).await;
}

/// Parent and child have the numbers 1 to 30 twice. Later appends change neither
/// the facts at an old pin nor their order.
#[tokio::test]
async fn a_pinned_view_with_equal_numbers_stays_as_it_is() {
    let Some((database, store)) = Database::create().await else {
        return;
    };
    let root = store.create_version(None, None).await.unwrap();
    let child = store.create_version(Some(&root), None).await.unwrap();
    for seq in 1..=30 {
        claim(
            &store,
            &root,
            &format!("p{seq}"),
            seq,
            "accepted",
            None,
            None,
        )
        .await;
        claim(
            &store,
            &child,
            &format!("c{seq}"),
            seq,
            "accepted",
            None,
            None,
        )
        .await;
    }
    let whole = FactQuery {
        as_of_seq: Some(30),
        ..Default::default()
    };
    let newest = FactQuery {
        limit: Some(7),
        ..whole.clone()
    };
    let before = store.slice_facts(&child, &whole).await.unwrap();
    assert_eq!(before.len(), 60);
    for seq in 31..=40 {
        claim(
            &store,
            &child,
            &format!("c{seq}"),
            seq,
            "accepted",
            None,
            None,
        )
        .await;
    }
    assert_eq!(store.slice_facts(&child, &whole).await.unwrap(), before);
    assert_eq!(
        store.slice_facts(&child, &newest).await.unwrap(),
        before[53..]
    );
    prepare(store.pool(), None).await.unwrap();
    assert_eq!(
        store.slice_facts(&child, &newest).await.unwrap(),
        before[53..]
    );
    database.drop(store).await;
}

const INSERT: &str =
    "INSERT INTO claims (tenant_id, id, version_id, seq, claim_type, subject, key, value, status,
                         provenance, origin)
     VALUES ($1, 'old', $2, 1, $3, 's', 'k', 'v', $4, $5, $6::text::jsonb)";

/// Every form of a claim: what the constraint admits is what a read accepts.
#[tokio::test]
async fn the_constraint_admits_what_a_read_accepts() {
    // What this Server writes is in the lists.
    assert!(CLAIM_TYPES.iter().all(|(n, v)| claim_type_str(*v) == *n));
    assert!(STATUSES.iter().all(|(n, v)| status_str(*v) == *n));
    assert!(PROVENANCES.iter().all(|(n, v)| provenance_str(*v) == *n));

    let Some((database, store)) = Database::create().await else {
        return;
    };
    let version = store.create_version(None, None).await.unwrap();
    let guide = include_str!("../../../docs/guides/server-1.7.md").replace("\r\n", "\n");
    let statements = guide.split_once("```sql\nALTER TABLE claims").unwrap().1;
    let statements = statements.split_once("```").unwrap().0;
    sqlx::raw_sql(&format!("ALTER TABLE claims{statements}"))
        .execute(store.pool())
        .await
        .unwrap();
    assert_eq!(prepare(store.pool(), None).await.unwrap(), Check::Done);

    let fields = [
        "kind",
        "source_id",
        "mapping_version",
        "row_key",
        "event_position",
        "observed_at",
        "evidence_id",
    ];
    let mut origins: Vec<serde_json::Value> = vec![
        serde_json::json!(null),
        serde_json::json!("text"),
        serde_json::json!({}),
    ];
    for changed in fields {
        for value in [None, Some("null"), Some("\"\""), Some("1"), Some("{}")] {
            let mut origin = serde_json::json!({"later": 1});
            for field in fields {
                origin[field] = "x".into();
            }
            match value {
                Some(json) => origin[changed] = serde_json::from_str(json).unwrap(),
                None => drop(origin.as_object_mut().unwrap().remove(changed)),
            }
            origins.push(origin);
        }
    }
    // For each form of an origin or an evidence: whether the database admits it
    // and whether a read decodes the text that PostgreSQL gives.
    let check = async |column: &str, json: &str| {
        let stored = sqlx::query(&format!(
            "INSERT INTO claims (tenant_id, id, version_id, seq, claim_type, subject, key, value,
                                 status, provenance, {column})
             VALUES ($1, 'x', $2, 1, 'fact', 's', 'k', 'v', 'accepted', 'witnessed',
                     $3::text::jsonb)"
        ))
        .bind(&store.tenant_id)
        .bind(&version)
        .bind(json)
        .execute(store.pool())
        .await;
        let text: String = sqlx::query_scalar("SELECT $1::text::jsonb::text")
            .bind(json)
            .fetch_one(store.pool())
            .await
            .unwrap();
        let readable = if column == "origin" {
            serde_json::from_str::<serde_json::Value>(&text)
                .and_then(serde_json::from_value::<ClaimOrigin>)
                .is_ok()
        } else {
            serde_json::from_str::<munarium_core::json::LiteralValue>(&text).is_ok()
        };
        let shown: String = json.chars().take(200).collect();
        assert_eq!(stored.is_ok(), readable, "{column} {shown}");
        if readable {
            store.get_claim("x").await.unwrap().unwrap();
            sqlx::query("DELETE FROM claims")
                .execute(store.pool())
                .await
                .unwrap();
        }
        readable
    };
    let mut admitted = 0;
    for origin in origins {
        admitted += usize::from(check("origin", &origin.to_string()).await);
    }
    assert_eq!(admitted, 4 + 3 * 3);

    let nested = |depth: usize, inner: &str| {
        let (open, close) = ("[{\"a\":".repeat(depth / 2), "}]".repeat(depth / 2));
        match depth % 2 {
            0 => format!("{open}{inner}{close}"),
            _ => format!("{open}[{inner}]{close}"),
        }
    };
    let mut admitted = Vec::new();
    for json in [
        "null".to_string(),
        nested(126, "1"),
        nested(127, ""),
        nested(127, "1"),
        "1e-400".into(),
        "1.7976931348623156224999e308".into(),
        "[{\"a\": -1.7976931348623156224999e308}]".into(),
        nested(128, "1"),
        nested(129, ""),
        "1.7976931348623156225e308".into(),
        "1e309".into(),
        "[{\"a\": -1e400}]".into(),
    ] {
        admitted.push(check("evidence", &json).await);
        // An origin keeps fields that it does not know.
        let origin = format!(
            "{{\"kind\":\"k\",\"source_id\":\"s\",\"mapping_version\":\"m\",\"row_key\":\"r\",\"later\":{json}}}"
        );
        check("origin", &origin).await;
    }
    assert_eq!(admitted, [[true; 7].as_slice(), &[false; 5]].concat());
    database.drop(store).await;
}

/// The newest fact is readable, and the claim before it is not. Each read fails,
/// as a read of all facts does.
#[tokio::test]
async fn one_claim_that_cannot_be_read_fails_every_read_of_its_lineage() {
    let Some((database, store)) = Database::create().await else {
        return;
    };
    let version = store.create_version(None, None).await.unwrap();
    claim(&store, &version, "new", 2, "accepted", None, None).await;
    let insert = async |status: &str| {
        sqlx::query(INSERT)
            .bind(&store.tenant_id)
            .bind(&version)
            .bind("fact")
            .bind(status)
            .bind("witnessed")
            .bind(None::<&str>)
            .execute(store.pool())
            .await
    };
    let run = async |statement: &str| {
        sqlx::raw_sql(statement)
            .execute(store.pool())
            .await
            .unwrap();
    };
    let newest = FactQuery {
        limit: Some(1),
        ..Default::default()
    };
    insert("withdrawn").await.unwrap();
    prepare(store.pool(), None).await.unwrap_err();
    store.slice_facts(&version, &newest).await.unwrap_err();
    run("DELETE FROM claims WHERE id = 'old'").await;
    // The first `prepare` has added the constraint, and only its check failed.
    run("ALTER TABLE claims DROP CONSTRAINT claims_readable_1").await;
    insert("accepted").await.unwrap();
    run("UPDATE claims SET evidence = '[1e400]' WHERE id = 'old'").await;
    prepare(store.pool(), None).await.unwrap_err();
    store.slice_facts(&version, &newest).await.unwrap_err();
    run("DELETE FROM claims WHERE id = 'old'").await;
    assert_eq!(prepare(store.pool(), None).await.unwrap(), Check::Done);
    assert_eq!(prepare(store.pool(), None).await.unwrap(), Check::Done);
    insert("withdrawn").await.unwrap_err();
    assert_eq!(
        store.slice_facts(&version, &newest).await.unwrap()[0].seq,
        2
    );

    // A newer Server starts: it replaces the constraint and then writes a value
    // that this one does not know.
    run("BEGIN;
         ALTER TABLE claims DROP CONSTRAINT claims_readable_1;
         ALTER TABLE claims ADD CONSTRAINT claims_readable_2
             CHECK (status IN ('accepted', 'disputed', 'withdrawn')) NOT VALID;
         COMMIT")
    .await;
    assert_eq!(prepare(store.pool(), None).await.unwrap(), Check::Replaced);
    insert("withdrawn").await.unwrap();
    store.slice_facts(&version, &newest).await.unwrap_err();
    run("DELETE FROM claims WHERE id = 'old';
         ALTER TABLE claims DROP CONSTRAINT claims_readable_2")
    .await;

    // The right name alone does not count.
    run("ALTER TABLE claims ADD CONSTRAINT claims_readable_1 CHECK (seq >= 0)").await;
    insert("withdrawn").await.unwrap();
    prepare(store.pool(), None).await.unwrap_err();
    store.slice_facts(&version, &newest).await.unwrap_err();
    database.drop(store).await;
}

#[tokio::test]
async fn a_role_without_the_table_reads_in_full_until_the_owner_has_added_the_constraint() {
    let Some((database, store)) = Database::create().await else {
        return;
    };
    let version = store.create_version(None, None).await.unwrap();
    claim(&store, &version, "new", 2, "accepted", None, None).await;
    let role = format!("reader_{}", uuid::Uuid::new_v4().simple());
    let run = async |statement: String| {
        sqlx::raw_sql(&statement)
            .execute(store.pool())
            .await
            .unwrap();
    };
    run(format!(
        "CREATE ROLE {role} LOGIN PASSWORD 'throwaway';
         GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA public TO {role}"
    ))
    .await;
    let options = (*store.pool().connect_options()).clone();
    let own = PgStore {
        pool: session::pool_options()
            .connect_with(options.username(&role).password("throwaway"))
            .await
            .unwrap(),
        ..store.clone()
    };
    let newest = FactQuery {
        limit: Some(1),
        ..Default::default()
    };
    assert_eq!(prepare(own.pool(), None).await.unwrap(), Check::NotAllowed);
    assert_eq!(own.slice_facts(&version, &newest).await.unwrap().len(), 1);
    // The work runs at the address of PostgreSQL itself, here as the owner.
    let direct = store.pool().connect_options();
    let found = prepare(own.pool(), Some(&direct)).await.unwrap();
    assert_eq!(found, Check::Done);
    assert_eq!(prepare(own.pool(), None).await.unwrap(), Check::Done);
    let mut db = own.pool().acquire().await.unwrap();
    let chain = [(version.clone(), Seq::MAX)];
    let part = part_of_claims(&mut db, &own.tenant_id, "claims", &chain, &newest, None).await;
    assert_eq!(part.unwrap().unwrap().len(), 1);
    drop(db);
    own.pool().close().await;
    run(format!("DROP OWNED BY {role}; DROP ROLE {role}")).await;
    database.drop(store).await;
}
