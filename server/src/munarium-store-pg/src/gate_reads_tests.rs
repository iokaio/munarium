// SPDX-License-Identifier: Apache-2.0
//! In an own database: the constraint refuses rows that other tests write.
use super::gate_reads::{prepare, GateReads};
use super::{own_database::Database, *};
use munarium_core::{gates::GateNeed, storage::load_snapshot};
use std::collections::BTreeSet;

/// `row` is the version, ID, number, subject, key, status and replaced claim.
type Row<'a> = (
    &'a str,
    &'a str,
    i64,
    &'a str,
    &'a str,
    &'a str,
    Option<&'a str>,
);

async fn claim(store: &PgStore, row: Row<'_>) {
    sqlx::query(
        "INSERT INTO claims (tenant_id, version_id, id, seq, subject, key, status, supersedes_id,
                             claim_type, value, provenance)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 'fact', 'v', 'witnessed')",
    )
    .bind(&store.tenant_id)
    .bind(row.0)
    .bind(row.1)
    .bind(row.2)
    .bind(row.3)
    .bind(row.4)
    .bind(row.5)
    .bind(row.6)
    .execute(store.pool())
    .await
    .unwrap();
}

fn need(keys: &[&str], subjects: &[&str]) -> GateNeed {
    let set =
        |names: &[&str]| -> BTreeSet<String> { names.iter().map(|n| n.to_string()).collect() };
    GateNeed {
        keys: set(keys),
        subjects: set(subjects),
    }
}

#[tokio::test]
async fn the_gates_read_by_key_only_with_the_constraint_and_valid_indexes() {
    let Some((database, store)) = Database::create().await else {
        return;
    };
    let store = store.with_gate_reads(GateReads::Keyed);
    let version = store.create_version(None, None).await.unwrap();
    let need = need(&["s.k"], &[]);
    let keyed = async || {
        let view = store.gate_view(&version, 9, &need).await.unwrap();
        view.is_some()
    };
    let run = async |statement: &str| {
        sqlx::raw_sql(statement)
            .execute(store.pool())
            .await
            .unwrap();
    };
    // A claim that no Server can read fails each read of its lineage, and so
    // each append. The indexes alone do not change that.
    claim(&store, (&version, "x", 1, "s", "k", "withdrawn", None)).await;
    assert!(prepare(store.pool(), None).await.unwrap());
    claim_values::prepare(store.pool(), None).await.unwrap_err();
    assert!(!keyed().await);
    load_snapshot(&store, &version, None, None, Some(9))
        .await
        .unwrap_err();
    run("DELETE FROM claims").await;
    claim_values::prepare(store.pool(), None).await.unwrap();
    assert!(keyed().await);

    // An interrupted build leaves an index that is not valid.
    run("UPDATE pg_index SET indisvalid = false
          WHERE indexrelid = 'claims_newest_of_subject'::regclass")
    .await;
    assert!(!keyed().await);
    assert!(prepare(store.pool(), None).await.unwrap());
    assert!(keyed().await);
    run("DROP INDEX anchors_of_key").await;
    assert!(!keyed().await);
    database.drop(store).await;
}

#[tokio::test]
async fn the_read_by_key_gives_the_deciding_part_of_the_view() {
    let Some((database, store)) = Database::create().await else {
        return;
    };
    assert!(prepare(store.pool(), None).await.unwrap());
    claim_values::prepare(store.pool(), None).await.unwrap();
    let root = store.create_version(None, None).await.unwrap();
    let child = store.create_version(Some(&root), None).await.unwrap();
    let sibling = store.create_version(Some(&root), None).await.unwrap();
    for row in [
        (&root, "c1", 1, "a", "b.c", "accepted", None),
        (&root, "c2", 2, "a.b", "c", "accepted", None),
        (&root, "c3", 3, "A", "b.c", "accepted", None),
        (&root, "c4", 4, "d", "e", "accepted", None),
        (&root, "c5", 5, "d", "e", "accepted", None),
        // Replaces the newest, so that the one before it counts again.
        (&child, "c6", 6, "d", "f", "disputed", Some("c5")),
        (&child, "c8", 8, "a", "b.c", "accepted", Some("c2")),
        (&sibling, "c9", 9, "d", "e", "accepted", Some("c4")),
        // Written on the parent below the head of the child.
        (&root, "c7", 7, "x", "y", "accepted", Some("c3")),
        (&root, "c11", 11, "", "", "accepted", None),
        (&root, "c12", 12, "other", "k", "accepted", None),
    ] {
        let (version, id, seq, subject, key, status, replaced) = row;
        claim(&store, (version, id, seq, subject, key, status, replaced)).await;
    }
    for (version, id, key, value, status, seq) in [
        (&root, "a1", "a.b.c", "1", "locked", 2),
        (&root, "a2", "a.b.c", "2", "locked", 9),
        (&child, "a3", "a.b.c", "3", "locked", 6),
        (&child, "a4", "d.e", "4", "released", 6),
        (&root, "a5", "x.y", "5", "locked", 3),
    ] {
        sqlx::query("INSERT INTO anchors (tenant_id, version_id, id, detail_key, locked_value, status, seq) VALUES ($1, $2, $3, $4, $5, $6, $7)")
            .bind(&store.tenant_id).bind(version).bind(id).bind(key).bind(value).bind(status).bind(seq)
            .execute(store.pool()).await.unwrap();
    }
    let keyed = store.clone().with_gate_reads(GateReads::Keyed);
    let compare = store.clone().with_gate_reads(GateReads::Compare);
    let needs = [
        need(&["a.b.c", "d.e"], &["a", "d"]),
        need(&["A.b.c", "x.y", "no.key"], &["a.b", "X", ""]),
        need(&["."], &[]),
        need(&[], &["d"]),
        need(&[], &[]),
    ];
    for version in [&root, &child, &sibling] {
        for pin in 0..=13 {
            let whole = load_snapshot(&store, version, None, None, Some(pin))
                .await
                .unwrap();
            for need in &needs {
                let expected = need.part_of(&whole);
                let read = keyed.gate_view(version, pin, need).await.unwrap().unwrap();
                let read = read.snapshot.unwrap();
                assert_eq!(read.facts, expected.facts, "{version} {pin} {need:?}");
                assert_eq!(read.anchors, expected.anchors, "{version} {pin} {need:?}");
                assert!(read.facts.len() <= need.keys.len() + need.subjects.len());
                let both = compare
                    .gate_view(version, pin, need)
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(both.compared, Some(true), "{version} {pin} {need:?}");
                assert_eq!(both.snapshot.unwrap().facts, whole.facts);
            }
        }
    }
    let first = &needs[0];
    assert!(store.gate_view(&child, 9, first).await.unwrap().is_none());
    let nul = need(&["a\0"], &[]);
    assert!(keyed.gate_view(&child, 9, &nul).await.unwrap().is_none());

    // An error of one read only is a difference. The gates read no promise.
    sqlx::query(
        "INSERT INTO promises (tenant_id, id, version_id, key, kind, description, seq)
         VALUES ($1, 'p', $2, 'k', 'k', 'd', -1)",
    )
    .bind(&store.tenant_id)
    .bind(&child)
    .execute(store.pool())
    .await
    .unwrap();
    let both = compare.gate_view(&child, 9, first).await.unwrap().unwrap();
    assert!(both.snapshot.is_err() && both.compared == Some(false));
    assert!(keyed.gate_view(&child, 9, first).await.unwrap().is_some());
    sqlx::query("DELETE FROM promises")
        .execute(store.pool())
        .await
        .unwrap();

    // One number in the parent and in the child for one key.
    claim(&store, (&root, "b8", 8, "a", "b.c", "accepted", None)).await;
    for store in [&keyed, &compare] {
        assert!(store.gate_view(&child, 9, first).await.unwrap().is_none());
        assert!(store.gate_view(&child, 7, first).await.unwrap().is_some());
        assert!(store.gate_view(&sibling, 9, first).await.unwrap().is_some());
    }
    database.drop(store).await;
}
