// SPDX-License-Identifier: Apache-2.0
//! In own databases: the division changes the table for everybody.
use super::*;
use crate::{
    claim_values,
    gate_reads::{self, GateReads},
    own_database::Database,
    PgStore, DEFAULT_TENANT,
};
use munarium_core::{
    gates::GateNeed,
    governance::GovernancePolicy,
    ledger::FactQuery,
    storage::{NewClaim, StorageBackend},
    types::{ClaimStatus, Digest},
};
use sqlx::{migrate::Migrator, Row};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};

fn fact(key: &str, value: &str, replaced: Option<&str>) -> NewClaim {
    let mut claim = NewClaim::fact("s", key, value);
    claim.supersedes_id = replaced.map(str::to_owned);
    claim
}

async fn append(store: &PgStore, version: &str, claim: NewClaim) -> String {
    let stored = store.append_claims(version, vec![claim], None).await;
    stored.unwrap().remove(0).id
}

/// As an older Server appends: with the function and the IDs of before.
async fn append_old(
    store: &PgStore,
    version: &str,
    id: &str,
    key: &str,
    replaced: Option<&str>,
) -> sqlx::Result<String> {
    sqlx::query_scalar(
        "SELECT outcome FROM append_claims($1, $2, $2, ARRAY[$2], NULL,
             (SELECT CASE WHEN metadata->'governance_policy' IS NOT NULL THEN jsonb_build_object(
                  'governance_policy', metadata->'governance_policy',
                  'governance_revision', metadata->'governance_revision') END
                FROM memory_versions WHERE tenant_id = $1 AND id = $2),
             ARRAY[$3], ARRAY['{}'::jsonb], ARRAY['fact'], ARRAY['s'], ARRAY[$4], ARRAY['old'],
             ARRAY[NULL], ARRAY['accepted'], ARRAY['witnessed'], ARRAY[$5], ARRAY[NULL],
             ARRAY[NULL]::jsonb[], ARRAY[NULL]::float8[], ARRAY[NULL], ARRAY[NULL]::jsonb[],
             '{}', '{}', '{}', '{}', '{}')",
    )
    .bind(DEFAULT_TENANT)
    .bind(version)
    .bind(id)
    .bind(key)
    .bind(replaced)
    .fetch_one(store.pool())
    .await
}

/// A certified answer that rests on these claims.
async fn certify(pool: &PgPool, name: &str, claims: &[&str]) {
    sqlx::query(
        "INSERT INTO certified_answers (tenant_id, author, session_id, runbook_ref, collections,
                                        source_ids, claim_ids, rule, match_key, contents)
         VALUES ($1, 'u', 's', 'r@1', '{c}', '{}', $3, 'r', $2, '{}')",
    )
    .bind(DEFAULT_TENANT)
    .bind(name)
    .bind(claims)
    .execute(pool)
    .await
    .unwrap();
}

async fn certified(pool: &PgPool, name: &str) -> bool {
    sqlx::query_scalar("SELECT contents IS NOT NULL FROM certified_answers WHERE match_key = $1")
        .bind(name)
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn values(store: &PgStore, version: &str, as_of_seq: Option<u64>) -> Vec<String> {
    let limited = FactQuery {
        as_of_seq,
        limit: Some(1_000),
        ..Default::default()
    };
    let all = FactQuery {
        as_of_seq,
        ..Default::default()
    };
    let read = async |query: &FactQuery| -> Vec<String> {
        let facts = store.slice_facts(version, query).await.unwrap();
        facts.into_iter().map(|c| c.value).collect()
    };
    // The limit takes another statement.
    let values = read(&limited).await;
    assert_eq!(values, read(&all).await);
    values
}

async fn run_all(pool: &PgPool, statements: &str) {
    sqlx::raw_sql(statements).execute(pool).await.unwrap();
}

async fn divide_fully(pool: &PgPool, parts: u16) -> Parts {
    assert_eq!(
        claim_values::prepare(pool, None).await.unwrap(),
        claim_values::Check::Done
    );
    loop {
        match prepare(pool, None, parts).await.unwrap() {
            Parts::Postponed => continue,
            done => return done,
        }
    }
}

/// Until a request waits for the table of claims or one of its parts.
async fn one_waits(pool: &PgPool) {
    let begin = std::time::Instant::now();
    while !sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (SELECT FROM pg_locks l JOIN pg_class c ON c.oid = l.relation
                          JOIN pg_database d ON d.oid = l.database
                         WHERE NOT l.granted AND c.relname LIKE 'claims%'
                           AND d.datname = current_database())",
    )
    .fetch_one(pool)
    .await
    .unwrap()
    {
        assert!(begin.elapsed() < Duration::from_secs(60), "nobody waits");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[test]
fn the_parts_cover_every_bucket_once() {
    for parts in [1, 2, 16, 1_000, u16::MAX] {
        let bounds = bounds(parts);
        assert_eq!(bounds.len(), usize::from(parts));
        assert_eq!((bounds[0].0, bounds[bounds.len() - 1].1), (1, BUCKETS + 1));
        assert!(bounds.windows(2).all(|w| w[0].1 == w[1].0));
        let size = |(from, to): &(u32, u32)| to - from;
        let smallest = bounds.iter().map(size).min().unwrap();
        assert!(smallest > 0 && bounds.iter().all(|b| size(b) <= smallest + 1));
    }
}

#[tokio::test]
async fn a_lineage_goes_on_in_its_part_and_keeps_its_claims_from_before() {
    let Some((database, store)) = Database::create().await else {
        return;
    };
    let pool = store.pool().clone();
    run_all(&pool, "GRANT SELECT ON claims TO PUBLIC").await;
    let old = store.create_version(None, None).await.unwrap();
    let first = append(&store, &old, fact("a", "a1", None)).await;
    let second = append(&store, &old, fact("b", "b1", None)).await;
    let third = append(&store, &old, fact("c", "c1", None)).await;
    certify(&pool, "replaced", &[&first]).await;
    certify(&pool, "disputed", &[&third]).await;
    let before = store.head(&old).await.unwrap();
    assert!(gate_reads::prepare(&pool, None).await.unwrap());

    // Appends and reads go on with handles that learn of the parts on the way.
    let stop = Arc::new(AtomicBool::new(false));
    let writer = tokio::spawn({
        let (store, old, stop) = (store.clone(), old.clone(), stop.clone());
        async move {
            let mut written = 0;
            while !stop.load(Ordering::SeqCst) {
                append(&store, &old, fact("w", "w", None)).await;
                written += 1;
                assert_eq!(values(&store, &old, None).await.len(), 3 + written);
            }
            written
        }
    });
    assert_eq!(divide_fully(&pool, 4).await, Parts::Ready(5));
    stop.store(true, Ordering::SeqCst);
    let written = writer.await.unwrap();
    assert_eq!(prepare(&pool, None, 9).await.unwrap(), Parts::Ready(5));

    // From old to new, and back with an older Server.
    let next = append(&store, &old, fact("a", "a2", Some(&first))).await;
    assert_ne!(store.claims.table_of(&next), OLD);
    assert_eq!(store.claims.table_of(&first), OLD);
    assert_eq!(
        store.superseded_by(&first).await.unwrap(),
        Some(next.clone())
    );
    assert!(!certified(&pool, "replaced").await);
    certify(&pool, "replaced again", &[&next]).await;
    let back = "claim-00000000000000000000000000000001";
    let outcome = append_old(&store, &old, back, "a", Some(&next)).await;
    assert_eq!(outcome.unwrap(), "ok");
    assert_eq!(
        store.superseded_by(&next).await.unwrap().as_deref(),
        Some(back)
    );
    assert!(!certified(&pool, "replaced again").await);
    assert!(certified(&pool, "disputed").await);
    let mut dispute = fact("c", "c2", None);
    dispute.status = ClaimStatus::Disputed;
    append(&store, &old, dispute).await;
    assert!(!certified(&pool, "disputed").await);

    let now = values(&store, &old, None).await;
    assert_eq!(now.len(), 3 + written);
    assert!(now.contains(&"old".to_owned()) && !now.iter().any(|v| v == "a1" || v == "a2"));
    assert_eq!(values(&store, &old, Some(before)).await, ["a1", "b1", "c1"]);
    for id in [&first, &next, &second] {
        assert_eq!(store.get_claim(id).await.unwrap().unwrap().id, **id);
    }
    // A child of an old root has its claims beside those of the root.
    let child = store.create_version(Some(&old), None).await.unwrap();
    append(&store, &child, fact("b", "b2", Some(&second))).await;
    let of_child = values(&store, &child, None).await;
    assert!(of_child.contains(&"b2".to_owned()) && !of_child.contains(&"b1".to_owned()));
    let need = GateNeed {
        keys: [String::from("s.b")].into(),
        subjects: Default::default(),
    };
    let keyed = store.clone().with_gate_reads(GateReads::Keyed);
    let head = store.head(&child).await.unwrap();
    let view = keyed.gate_view(&child, head, &need).await.unwrap().unwrap();
    assert!(view.snapshot.unwrap().facts.iter().any(|c| c.value == "b2"));

    // A connection has room for few locks of its own. So an append and a read lock
    // the parts of their lineage only.
    let claim = vec![fact("w", "w", None)];
    let appended = store.append_claims_uncommitted(&old, claim, None).await;
    let mut tx = appended.unwrap().0;
    let place = store.place(&old).await.unwrap();
    let query = FactQuery {
        limit: Some(5),
        ..Default::default()
    };
    let chain = [old.clone()];
    crate::visible_claims(
        &mut tx,
        DEFAULT_TENANT,
        &place.source(),
        &chain,
        &query,
        None,
    )
    .await
    .unwrap();
    let locked: Vec<String> = sqlx::query_scalar(
        "SELECT relname::text FROM pg_locks JOIN pg_class c ON c.oid = relation
          WHERE pid = pg_backend_pid() AND relname ~ '^claims_[0-9]+$' GROUP BY 1 ORDER BY 1",
    )
    .fetch_all(&mut *tx)
    .await
    .unwrap();
    assert_eq!(locked, place.tables);
    drop(tx);

    // A new lineage has nothing in the old part, and an older Server cannot put
    // something there.
    let new = store.create_version(None, None).await.unwrap();
    let own = append(&store, &new, fact("a", "n", None)).await;
    let place = store.place(&new).await.unwrap();
    assert_eq!(place.tables, [store.claims.table_of(&own)]);
    let refused = append_old(&store, &new, &format!("{back}x"), "a", None).await;
    assert!(refused.unwrap_err().to_string().contains("1.7.0"));
    assert_eq!(values(&store, &new, None).await, ["n"]);

    // One ID cannot be in two parts.
    for bucket in ["0", "1"] {
        let twice = sqlx::query(&format!(
            "INSERT INTO claims SELECT (c).* FROM (
                 SELECT jsonb_populate_record(c, '{{\"bucket\": {bucket}, \"seq\": 99}}') AS c
                   FROM claims c WHERE id = $1) AS changed"
        ))
        .bind(&next)
        .execute(&pool)
        .await;
        assert_eq!(code(&twice.unwrap_err()).as_deref(), Some("23514"));
    }
    let (parts, rights, statistics): (i64, i64, bool) = sqlx::query_as(
        "SELECT count(*), count(*) FILTER (WHERE EXISTS (
                    SELECT FROM aclexplode(c.relacl) AS r WHERE r.grantee = 0)),
                (SELECT reltuples > 0 FROM pg_class WHERE oid = 'claims'::regclass)
           FROM pg_class c WHERE c.relname LIKE 'claims%' AND c.relkind IN ('r', 'p')",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!((parts, rights, statistics), (6, 6, true));
    database.drop(store).await;
}

#[tokio::test]
async fn nothing_changes_while_something_stands_in_the_way() {
    let Some((database, store)) = Database::create().await else {
        return;
    };
    let pool = store.pool().clone();
    let version = store.create_version(None, None).await.unwrap();
    append(&store, &version, fact("a", "a", None)).await;
    let form = async || -> String {
        sqlx::query_scalar(
            "SELECT relkind::text || (SELECT string_agg(conname, ' ' ORDER BY conname) FROM pg_constraint
                                 WHERE conrelid = c.oid)
               FROM pg_class c WHERE oid = 'claims'::regclass",
        )
        .fetch_one(&pool)
        .await
        .unwrap()
    };
    assert_eq!(prepare(&pool, None, 2).await.unwrap(), Parts::Unchecked);
    run_all(&pool, "CREATE INDEX mine ON claims (value)").await;
    let Parts::Additions(names) = divide_fully(&pool, 2).await else {
        panic!("the index would be lost");
    };
    assert_eq!(names, "index mine");
    run_all(&pool, "DROP INDEX mine").await;
    run_all(
        &pool,
        "INSERT INTO server_replica_heartbeats
             (environment_id, replica_id, instance_id, version, plane, replica_count, expires_at)
         VALUES ('e', 'old', 'old', '1.6.0', 'rest', 1, now())",
    )
    .await;
    assert_eq!(divide_fully(&pool, 2).await, Parts::OlderServer);
    run_all(&pool, "DELETE FROM server_replica_heartbeats").await;
    let before = form().await;

    // IDs of before have no fixed form, so one can look like a new one.
    for id in [
        "claim-3d7e65a1b2c38def9abcdef012345678",
        "claim-000065a1b2c38def9abcdef012345678",
    ] {
        assert_eq!(
            append_old(&store, &version, id, "b", None).await.unwrap(),
            "ok"
        );
        assert_eq!(
            divide_fully(&pool, 2).await,
            Parts::ReservedId(id.to_owned())
        );
        assert_eq!(form().await, before);
        assert!(store.get_claim(id).await.unwrap().is_some());
        sqlx::query("DELETE FROM claims WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await
            .unwrap();
    }
    assert_eq!(divide_fully(&pool, 2).await, Parts::Ready(3));
    database.drop(store).await;
}

/// The first look at the table is over when these changes are made.
#[tokio::test]
async fn a_change_shortly_before_the_exchange_is_not_lost() {
    let Some((database, store)) = Database::create().await else {
        return;
    };
    let pool = store.pool().clone();
    assert_eq!(
        claim_values::prepare(&pool, None).await.unwrap(),
        claim_values::Check::Done
    );
    let mut conn = pool.acquire().await.unwrap();
    assert_eq!(check(&mut conn).await.unwrap(), None);
    // The first statement is open while the division begins. The second one comes
    // when the division waits for it.
    for (open, then) in [
        ("DROP INDEX idx_claims_supersedes", "SELECT 1"),
        (
            "LOCK TABLE claims IN ROW EXCLUSIVE MODE",
            "GRANT SELECT ON claims TO PUBLIC",
        ),
    ] {
        let mut other = pool.begin().await.unwrap();
        run(&mut other, open.to_owned()).await.unwrap();
        let meanwhile = async {
            one_waits(&pool).await;
            run_all(&pool, then).await;
            other.commit().await.unwrap();
        };
        let (found, ()) = tokio::join!(divide(&mut conn, 2), meanwhile);
        assert_eq!(found.unwrap(), Some(Parts::Postponed), "{open}");
        assert_eq!(state(&mut conn).await.unwrap().0, 0);
    }
    assert_eq!(divide(&mut conn, 2).await.unwrap(), None);
    let readable: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_class c, aclexplode(c.relacl) AS r
          WHERE c.relname LIKE 'claims%' AND r.grantee = 0 AND r.privilege_type = 'SELECT'",
    )
    .fetch_one(&mut *conn)
    .await
    .unwrap();
    // The table and its three parts.
    assert_eq!(readable, 4);
    drop(conn);
    database.drop(store).await;
}

/// Server 1.6 keeps these statements prepared on its connections.
const OF_1_6: [&str; 3] = [
    "SELECT * FROM claims WHERE tenant_id = $1 AND version_id = ANY($2) ORDER BY seq",
    "SELECT * FROM claims WHERE tenant_id = $1 AND version_id = ANY($2)",
    "SELECT * FROM claims WHERE tenant_id = $1 AND id = $2",
];

#[tokio::test]
async fn a_running_1_6_server_still_reads_claims_after_the_migrations() {
    let Some((database, url)) = Database::empty("").await else {
        return;
    };
    let mut older = PgConnection::connect(&url).await.unwrap();
    let mut released: Migrator = sqlx::migrate!("./migrations");
    released.migrations.to_mut().retain(|m| m.version <= 103);
    released.run(&mut older).await.unwrap();
    let read = async |older: &mut PgConnection, version: &str, id: &str| {
        let mut found = Vec::new();
        for statement in OF_1_6 {
            let query = sqlx::query(statement).bind(DEFAULT_TENANT);
            let query = match statement.contains("ANY") {
                true => query.bind(vec![version.to_owned()]),
                false => query.bind(id.to_owned()),
            };
            let rows = query.fetch_all(&mut *older).await.unwrap();
            found.extend(rows.iter().map(|row| row.get::<String, _>("value")));
        }
        found
    };
    assert!(read(&mut older, "none", "none").await.is_empty());
    let store = PgStore::connect(&url, DEFAULT_TENANT).await.unwrap();
    let version = store.create_version(None, None).await.unwrap();
    let id = append(&store, &version, fact("a", "a1", None)).await;
    assert_eq!(read(&mut older, &version, &id).await, ["a1", "a1", "a1"]);
    database.drop(store).await;
}

/// The Server has one connection, so that each statement is prepared there
/// before the table changes.
#[tokio::test]
async fn prepared_reads_go_on_when_the_table_gets_its_column_and_its_parts() {
    let Some((database, url)) = Database::empty("").await else {
        return;
    };
    let other = PgStore::connect(&url, DEFAULT_TENANT).await.unwrap();
    let store = PgStore::connect_with_pool_size(&url, DEFAULT_TENANT, 1)
        .await
        .unwrap();
    assert_eq!(
        claim_values::prepare(other.pool(), None).await.unwrap(),
        claim_values::Check::Done
    );
    assert!(gate_reads::prepare(other.pool(), None).await.unwrap());
    let connection = async || -> i32 {
        let pid = sqlx::query_scalar("SELECT pg_backend_pid()");
        pid.fetch_one(store.pool()).await.unwrap()
    };
    let begin = connection().await;
    let version = store.create_version(None, None).await.unwrap();
    let keyed = store.clone().with_gate_reads(GateReads::Keyed);
    let old = GovernancePolicy::default().revision().unwrap();
    let check_all = async |expected: &[String], last: &str| {
        assert_eq!(values(&store, &version, None).await, expected);
        let one = store.get_claim(last).await.unwrap().unwrap();
        assert_eq!(Some(&one.value), expected.last());
        let head = store.head(&version).await.unwrap();
        let (facts, at) = store
            .facts_and_head(&version, &FactQuery::default())
            .await
            .unwrap();
        assert_eq!((facts.len(), at), (expected.len(), head));
        let need = GateNeed {
            keys: [String::from("s.k0")].into(),
            subjects: [String::from("s")].into(),
        };
        let view = keyed.gate_view(&version, head, &need).await.unwrap();
        let seen = view.unwrap().snapshot.unwrap().facts;
        assert!(seen.iter().any(|c| c.value == "v0"));
        assert!(seen.iter().any(|c| Some(&c.value) == expected.last()));
        // A new policy is compared with every fact.
        let child = serde_json::json!({
            "governance_policy": {"schema_version": 1, "values": [
                {"subject": "s", "key": "k0", "comparison": "exact-string-v1"}]},
            "governance_transition": {
                "from_revision": old, "expected_head": head, "reason": "test"},
        });
        store
            .create_version(Some(&version), Some(child))
            .await
            .unwrap();
    };
    let mut expected = Vec::new();
    let mut last = String::new();
    let mut conn = other.pool().acquire().await.unwrap();
    for step in ["", "the column", "the parts"] {
        match step {
            "the column" => assert_eq!(check(&mut conn).await.unwrap(), None),
            "the parts" => assert_eq!(divide(&mut conn, 2).await.unwrap(), None),
            _ => {}
        }
        if !expected.is_empty() {
            check_all(&expected, &last).await;
        }
        let (key, value) = (
            format!("k{}", expected.len()),
            format!("v{}", expected.len()),
        );
        last = append(&store, &version, fact(&key, &value, None)).await;
        expected.push(value);
        check_all(&expected, &last).await;
    }
    assert_eq!(connection().await, begin);
    drop(conn);
    other.pool().close().await;
    database.drop(store).await;
}

/// A change of the whole table locks it first and then its parts, that of bucket
/// 0 before the others. Requests need the same order.
#[tokio::test]
async fn a_request_and_a_change_of_the_divided_table_both_succeed() {
    let Some((database, store)) = Database::create().await else {
        return;
    };
    let pool = store.pool().clone();
    let version = store.create_version(None, None).await.unwrap();
    append(&store, &version, fact("a", "a", None)).await;
    assert_eq!(divide_fully(&pool, 2).await, Parts::Ready(3));
    // From now on this handle names the parts.
    append(&store, &version, fact("b", "b", None)).await;
    // With a stored digest, a view reads its facts with the limit.
    let digest = Digest {
        version_id: version.clone(),
        tier: 0,
        scope_path: String::new(),
        content: String::new(),
        content_hash: String::new(),
        built_from_seq: 1,
    };
    store.upsert_digest(&digest).await.unwrap();
    for (first, kind) in [
        ("ONLY claims", "append"),
        ("ONLY claims", "read"),
        ("ONLY claims, ONLY claims_00000", "read"),
        ("ONLY claims", "view"),
    ] {
        let mut change = pool.begin().await.unwrap();
        run(
            &mut change,
            format!("LOCK TABLE {first} IN ACCESS EXCLUSIVE MODE"),
        )
        .await
        .unwrap();
        let request = async {
            match kind {
                "append" => drop(append(&store, &version, fact("c", "c", None)).await),
                "read" => assert_eq!(values(&store, &version, None).await, ["a", "b", "c"]),
                _ => {
                    let view = store.snapshot(&version, None, Some(2), None).await;
                    assert_eq!(view.unwrap().facts.len(), 2);
                }
            }
        };
        let meanwhile = async {
            one_waits(&pool).await;
            let rest = "LOCK TABLE claims IN ACCESS EXCLUSIVE MODE";
            run(&mut change, rest.to_owned()).await.unwrap();
            change.commit().await.unwrap();
        };
        tokio::join!(request, meanwhile);
    }
    database.drop(store).await;
}

/// Both indexes of the gates are missing when the table is divided.
#[tokio::test]
async fn an_interrupted_index_goes_on_with_each_part() {
    let Some((database, store)) = Database::create().await else {
        return;
    };
    let pool = store.pool().clone();
    let (name, columns) = CLAIMS_OF_KEY;
    // Valid, but on the old part only.
    assert_eq!(divide_fully(&pool, 3).await, Parts::Ready(4));
    run_all(
        &pool,
        &format!("CREATE INDEX {name} ON claims_00000 {columns}"),
    )
    .await;
    gate_reads::prepare(&pool, None).await.unwrap_err();
    run_all(&pool, &format!("DROP INDEX {name}")).await;

    // Stopped after one part was ready, one built, and one not finished.
    let bounds = bounds(3);
    let part = |n: usize| format!("claims_{:05}", bounds[n].0);
    let own = |n: usize| part_index(&part(n), name);
    for statement in [
        format!("CREATE INDEX {name} ON ONLY claims {columns}"),
        format!("CREATE INDEX {} ON {} {columns}", own(0), part(0)),
        format!("ALTER INDEX {name} ATTACH PARTITION {}", own(0)),
        format!("CREATE INDEX {} ON {} {columns}", own(1), part(1)),
        format!("CREATE INDEX {} ON {} {columns}", own(2), part(2)),
        format!(
            "UPDATE pg_index SET indisvalid = false WHERE indexrelid = '{}'::regclass",
            own(2)
        ),
    ] {
        run_all(&pool, &statement).await;
    }
    assert!(gate_reads::prepare(&pool, None).await.unwrap());
    let attached: Vec<(String, i64)> = sqlx::query_as(
        "SELECT i.indexrelid::regclass::text,
                (SELECT count(*) FROM pg_inherits a JOIN pg_index x ON x.indexrelid = a.inhrelid
                  WHERE a.inhparent = i.indexrelid AND x.indisvalid)
           FROM pg_index i WHERE i.indrelid = 'claims'::regclass AND i.indisvalid ORDER BY 1",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    let all: Vec<(String, i64)> = [
        CLAIMS_OF_KEY.0,
        CLAIMS_OF_SUBJECT.0,
        INDEXES[1].0,
        INDEXES[0].0,
    ]
    .map(|name| (name.to_owned(), 4))
    .into();
    assert_eq!(attached, all);
    database.drop(store).await;
}
