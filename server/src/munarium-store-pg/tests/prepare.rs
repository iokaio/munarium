// SPDX-License-Identifier: Apache-2.0
//! The former files of the migrations that changed before 1.7.0, the present
//! files, and the present files after a preparation give the same data and,
//! except for [`KEPT`], the same schema.
use munarium_store_pg::{migrate, prepare};
use sqlx::{
    migrate::{Migration, Migrator},
    postgres::PgConnectOptions,
    Executor, PgConnection, PgPool,
};
use std::borrow::Cow;

const RELEASED: i64 = 103;

const FORMER: [(i64, &str); 10] = [
    (
        104,
        include_str!("former_migrations/0104_mcp_tool_sets.sql"),
    ),
    (
        109,
        include_str!("former_migrations/0109_application_credentials.sql"),
    ),
    (114, include_str!("former_migrations/0114_audit_trace.sql")),
    (
        116,
        include_str!("former_migrations/0116_mcp_set_policy.sql"),
    ),
    (118, include_str!("former_migrations/0118_review_queue.sql")),
    (
        121,
        include_str!("former_migrations/0121_application_grants.sql"),
    ),
    (138, include_str!("former_migrations/0138_run_leases.sql")),
    (
        142,
        include_str!("former_migrations/0142_interaction_ranges.sql"),
    ),
    (
        145,
        include_str!("former_migrations/0145_lineage_numbers.sql"),
    ),
    (
        162,
        include_str!("former_migrations/0162_cleanup_turns.sql"),
    ),
];

/// How a database with the former 0142 differs: the keys of the audit records
/// and one function.
const KEPT: [&str; 13] = [
    "constraint interactions interactions_pkey PRIMARY KEY (tenant_id, id, created_at) t",
    "constraint interactions interactions_tenant_id_id_created_at_key UNIQUE (tenant_id, id, created_at) t",
    "constraint interactions_prior interactions_pkey PRIMARY KEY (tenant_id, id) t",
    "constraint interactions_prior interactions_range_key PRIMARY KEY (tenant_id, id, created_at) t",
    "constraint interactions_prior interactions_range_key UNIQUE (tenant_id, id, created_at) t",
    "constraint interactions_r_time interactions_r_time_pkey PRIMARY KEY (tenant_id, id, created_at) t",
    "constraint interactions_r_time interactions_r_time_tenant_id_id_created_at_key UNIQUE (tenant_id, id, created_at) t",
    "index CREATE UNIQUE INDEX interactions_pkey ON ONLY public.interactions USING",
    "index CREATE UNIQUE INDEX interactions_pkey ON public.interactions_prior USING",
    "index CREATE UNIQUE INDEX interactions_r_time_pkey ON public.interactions_r_time USING",
    "index CREATE UNIQUE INDEX interactions_r_time_tenant_id_id_created_at_key ON public.interactions_r_time USING",
    "index CREATE UNIQUE INDEX interactions_tenant_id_id_created_at_key ON ONLY public.interactions USING",
    "function finish_interaction_retirement() ",
];

/// Rows of 1.6. The highest number of the lineage is in a promise of the
/// second version.
const ROWS: &str = "
INSERT INTO tenants (id, slug) VALUES ('lake', 'lake');
INSERT INTO memory_versions (tenant_id, id, parent_id, lineage_root_id)
    VALUES ('lake', 'root', NULL, 'root'), ('lake', 'child', 'root', 'root');
INSERT INTO lineage_heads (tenant_id, lineage_root_id, current_seq) VALUES ('lake', 'root', 9);
INSERT INTO anchors (tenant_id, id, version_id, detail_key, locked_value, seq)
    VALUES ('lake', 'a1', 'root', 'depth', '12 m', 3);
INSERT INTO promises (tenant_id, id, version_id, key, kind, description, seq, fulfilled_seq)
    VALUES ('lake', 'p1', 'child', 'survey', 'task', 'survey the bed', 4, 7);
INSERT INTO mesh_counters (tenant_id, version_id, key, scope_path, seq)
    VALUES ('lake', 'root', 'boats', 'north', 5);
INSERT INTO gate_findings (tenant_id, version_id, seq, rule_id, severity, message)
    SELECT 'lake', 'root', n, 'depth-limit', 'warn', repeat('deep ', 40)
      FROM generate_series(1, 90000) AS n;
INSERT INTO access_tokens (tenant_id, jti, uid, access_level, compartments, scopes, issued_by, expires_at)
    VALUES ('lake', 'tok-1', 'reader', 1, '{}', ARRAY['query'], 'op', now() + interval '1 hour');
INSERT INTO mcp_invocations (invocation_id, tenant_id, uid, token_jti, request_id, tool,
                             protocol_version, form, instance_id)
    VALUES ('mci-1', 'lake', 'reader', 'tok-1', 'req', 'list', '2026-07-28', 'read', 'one');
INSERT INTO index_versions (tenant_id, id, shape_ref, manifest, collection_id)
    VALUES ('lake', 'idx-1', 'survey@1', '{}', 'north');
INSERT INTO index_artifacts (tenant_id, index_version_id, artifact_id, engine_id, state,
                             format_version, artifact_uri, artifact_plan, artifact_plan_sha256,
                             artifact_manifest, bytes_len, file_count)
    VALUES ('lake', 'idx-1', 'art-1', 'tantivy', 'verified', 1, 'mem://art-1', '{}', 'plan', '{}', 1, 1);
INSERT INTO index_build_attempts (tenant_id, attempt_id, index_version_id, artifact_plan_sha256,
                                  mode, state, owner_node_id, lease_expires_at)
    VALUES ('lake', 'att-1', 'idx-1', 'plan', 'direct', 'sealed', 'one', now());
INSERT INTO source_retention (tenant_id, source_id, path, hold)
    VALUES ('lake', 'src-1', 'survey/north.txt', true);";

/// What a 1.6 Server writes after the preparation, with a higher number.
const LATER: &str = "
INSERT INTO gate_findings (tenant_id, version_id, seq, rule_id, severity, message)
    VALUES ('lake', 'root', 90001, 'depth-limit', 'warn', 'deeper');
INSERT INTO anchors (tenant_id, id, version_id, detail_key, locked_value, seq)
    VALUES ('lake', 'a2', 'child', 'width', '80 m', 8);";

/// The preparation of 0142 in `docs/ops/clustering.md`.
const AUDIT: [&str; 3] = [
    "CREATE UNIQUE INDEX CONCURRENTLY interactions_range_key
         ON interactions (tenant_id, id, created_at)",
    "DO $$ BEGIN
         EXECUTE format('ALTER TABLE interactions ADD CONSTRAINT prior_end
             CHECK (created_at < %L::timestamptz) NOT VALID', clock_timestamp() + interval '7 days');
     END $$",
    "ALTER TABLE interactions VALIDATE CONSTRAINT prior_end",
];

/// What an interrupted preparation leaves.
const INTERRUPTED: &str = "
COMMENT ON COLUMN lineage_heads.other_seq IS NULL;
UPDATE lineage_heads SET other_seq = 0;
ALTER TABLE gate_findings DROP CONSTRAINT gate_findings_prepared;
UPDATE gate_findings SET finding_id = NULL WHERE seq BETWEEN 80001 AND 90000;
SELECT setval('gate_findings_prepared_seq', 80000);
ALTER TABLE gate_findings ADD CONSTRAINT gate_findings_prepared
    CHECK (finding_id IS NOT NULL) NOT VALID;
UPDATE pg_constraint SET convalidated = false
 WHERE conname = 'mcp_invocations_tool_set_source_check';
DROP INDEX gate_finding_identity;
UPDATE pg_index SET indisvalid = false WHERE indexrelid = 'access_tokens_age'::regclass;
UPDATE pg_index SET indisvalid = false WHERE indexrelid = 'index_versions_of_collection'::regclass;
DROP INDEX source_retention_holds;
UPDATE pg_index SET indisvalid = false WHERE indexrelid = 'gate_findings_matrix_time'::regclass;";

/// Without the time of the run, which is in the names and the bounds of partitions.
const SCHEMA: &str = r"
SELECT regexp_replace(line, '_\d{12,}|''\d{4}-[-:. \d]+\+00''', '_time', 'g') FROM (
SELECT format('column %s.%s %s %s %s %s %s', c.relname, a.attname,
              format_type(a.atttypid, a.atttypmod), a.attnotnull, a.attidentity,
              pg_get_expr(d.adbin, d.adrelid), col_description(c.oid, a.attnum)) AS line
  FROM pg_class c JOIN pg_attribute a ON a.attrelid = c.oid AND a.attnum > 0 AND NOT a.attisdropped
  LEFT JOIN pg_attrdef d ON d.adrelid = c.oid AND d.adnum = a.attnum
 WHERE c.relnamespace = 'public'::regnamespace AND c.relkind IN ('r', 'p')
UNION ALL
SELECT format('constraint %s %s %s %s', conrelid::regclass, conname, pg_get_constraintdef(oid), convalidated)
  FROM pg_constraint WHERE connamespace = 'public'::regnamespace
UNION ALL
SELECT format('index %s %s', pg_get_indexdef(i.indexrelid), i.indisvalid)
  FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid WHERE c.relnamespace = 'public'::regnamespace
UNION ALL
SELECT format('sequence %s %s %s %s %s %s %s', s.seqrelid::regclass, format_type(s.seqtypid, NULL),
              s.seqstart, s.seqincrement, s.seqmax, d.refobjid::regclass, d.refobjsubid)
  FROM pg_sequence s LEFT JOIN pg_depend d ON d.objid = s.seqrelid AND d.deptype IN ('a', 'i')
UNION ALL
SELECT format('trigger %s', pg_get_triggerdef(oid)) FROM pg_trigger WHERE NOT tgisinternal
UNION ALL
SELECT format('function %s %s', p.oid::regprocedure, pg_get_functiondef(p.oid))
  FROM pg_proc p WHERE p.pronamespace = 'public'::regnamespace AND p.prokind = 'f'
   AND NOT EXISTS (SELECT FROM pg_depend d WHERE d.objid = p.oid AND d.deptype = 'e')) AS schema
ORDER BY 1";

#[derive(Clone, Copy, PartialEq, Debug)]
enum Way {
    Former,
    Present,
    Prepared,
    Interrupted,
}

#[tokio::test]
async fn former_present_and_prepared_migrations_give_the_same_database() {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        eprintln!("SKIPPED: MUNARIUM_TEST_DATABASE_URL is unset");
        return;
    };
    let admin = PgPool::connect(&url).await.unwrap();
    for filled in [false, true] {
        let mut expected = None;
        let mut present = None;
        for way in [Way::Former, Way::Present, Way::Prepared, Way::Interrupted] {
            if way == Way::Interrupted && !filled {
                continue;
            }
            let name = format!("prepare_{}", uuid::Uuid::new_v4().simple());
            sqlx::query(&format!("CREATE DATABASE {name}"))
                .execute(&admin)
                .await
                .unwrap();
            let options = url.parse::<PgConnectOptions>().unwrap().database(&name);
            let result = tokio::spawn(update(options, way, filled)).await;
            sqlx::query(&format!("DROP DATABASE {name} WITH (FORCE)"))
                .execute(&admin)
                .await
                .unwrap();
            let (schema, rows) = result.unwrap();
            let (former_schema, former_rows) =
                expected.get_or_insert_with(|| (schema.clone(), rows.clone()));
            let mut differs = differences(former_schema, &schema);
            differs.retain(|line| !KEPT.iter().any(|start| line.starts_with(start)));
            assert!(differs.is_empty(), "{way:?}: {differs:#?}");
            assert_eq!(&rows, former_rows, "{way:?}");
            if way != Way::Former {
                let differs = differences(present.get_or_insert_with(|| schema.clone()), &schema);
                assert!(differs.is_empty(), "{way:?}: {differs:#?}");
            }
        }
    }
}

/// Equal lines count once, because the number of time ranges depends on the
/// cutoff in [`AUDIT`].
fn differences(one: &[String], other: &[String]) -> Vec<String> {
    let lacking = one.iter().filter(|line| !other.contains(line));
    let added = other.iter().filter(|line| !one.contains(line));
    lacking.chain(added).cloned().collect()
}

async fn update(options: PgConnectOptions, way: Way, filled: bool) -> (Vec<String>, Vec<String>) {
    // Shorter than the reader below, as a role or a database can have it.
    let pool = PgPool::connect_with(options.options([("lock_timeout", "100ms")]))
        .await
        .unwrap();
    let mut conn = pool.acquire().await.unwrap();
    let mut released: Migrator = sqlx::migrate!("./migrations");
    released
        .migrations
        .to_mut()
        .retain(|m| m.version <= RELEASED);
    released.run(&pool).await.unwrap();
    if filled {
        conn.execute(ROWS).await.unwrap();
    }
    if matches!(way, Way::Prepared | Way::Interrupted) {
        prepare(&mut conn, way).await;
        // A 1.6 Server can still start.
        released.run(&pool).await.unwrap();
    }
    if filled {
        conn.execute(LATER).await.unwrap();
    }
    if way == Way::Former {
        former().run(&pool).await.unwrap();
        assert!(migrate::complete(&mut conn).await.unwrap());
    }
    if way == Way::Interrupted {
        // The removal of the invalid index waits for this reader.
        let mut reader = pool.begin().await.unwrap();
        reader
            .execute("LOCK TABLE access_tokens IN ACCESS SHARE MODE")
            .await
            .unwrap();
        tokio::spawn(async move {
            reader.execute("SELECT pg_sleep(1)").await.unwrap();
            reader.rollback().await.unwrap();
        });
    }
    if way == Way::Prepared {
        // This process ends after the last migration. The next start does the rest.
        sqlx::migrate!("./migrations").run(&pool).await.unwrap();
        let left: bool = sqlx::query_scalar(
            "SELECT to_regclass('gate_findings_prepared_seq') IS NOT NULL
                AND EXISTS (SELECT FROM pg_constraint WHERE conname = 'gate_findings_prepared')",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(left);
    }
    migrate::run(&mut conn, None, false).await.unwrap();
    assert!(migrate::complete(&mut conn).await.unwrap());
    let schema = sqlx::query_scalar(SCHEMA).fetch_all(&pool).await.unwrap();
    let rows = sqlx::query_scalar(
        "SELECT format('%s %s %s', lineage_root_id, current_seq, other_seq) FROM lineage_heads
         UNION ALL
         SELECT format('%s %s', count(*), count(*) FILTER (WHERE seq <> place))
           FROM (SELECT seq, row_number() OVER (ORDER BY finding_id) AS place FROM gate_findings) f",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    // The present files are recorded, and another file is refused.
    sqlx::migrate!("./migrations").run(&pool).await.unwrap();
    conn.execute("UPDATE _sqlx_migrations SET checksum = '\\x00' WHERE version = 104")
        .await
        .unwrap();
    let refusal = migrate::run(&mut conn, None, false)
        .await
        .unwrap_err()
        .to_string();
    assert!(refusal.contains("104"), "{refusal}");
    (schema, rows)
}

async fn prepare(conn: &mut PgConnection, way: Way) {
    let before = migrate::status(conn).await.unwrap();
    assert!(before.tables.iter().all(|t| !t.prepared));
    let after = prepare::run(conn, None).await.unwrap();
    assert_eq!(after.pending, before.pending);
    let apart: bool = sqlx::query_scalar(
        "SELECT seqmax < (SELECT last_value FROM gate_findings_finding_id_seq)
           FROM pg_sequence WHERE seqrelid = 'gate_findings_prepared_seq'::regclass",
    )
    .fetch_one(&mut *conn)
    .await
    .unwrap();
    assert!(apart, "an old finding could get the number of a new one");
    for table in &after.tables {
        // No former file of these two is kept: no release has 0175 or 0184.
        let changed = [175, 184].contains(&table.migration)
            || table.migration != 142
                && FORMER
                    .iter()
                    .any(|(version, _)| *version == table.migration);
        assert_eq!(table.prepared, changed, "{table:?}");
    }
    for statement in AUDIT {
        conn.execute(statement).await.unwrap();
    }
    let status = migrate::status(conn).await.unwrap();
    assert!(status
        .tables
        .iter()
        .any(|t| t.migration == 142 && t.prepared));
    if way == Way::Prepared {
        // A second start builds an index that was left invalid, and finds the rest done.
        conn.execute(
            "UPDATE pg_index SET indisvalid = false
              WHERE indexrelid = 'index_artifacts_kept'::regclass",
        )
        .await
        .unwrap();
        let again = prepare::run(conn, None).await.unwrap();
        let prepared = again
            .tables
            .iter()
            .filter(|t| t.migration == 175 && t.prepared);
        assert_eq!(prepared.count(), 4);
    }
    if way == Way::Interrupted {
        conn.execute(INTERRUPTED).await.unwrap();
        let status = migrate::status(conn).await.unwrap();
        for version in [104, 118, 145, 162, 175, 184] {
            let table = status.tables.iter().find(|t| t.migration == version);
            assert!(!table.unwrap().prepared, "{version}");
        }
    }
}

fn former() -> Migrator {
    let mut migrator: Migrator = sqlx::migrate!("./migrations");
    for migration in migrator.migrations.to_mut() {
        if let Some((_, sql)) = FORMER.iter().find(|(v, _)| *v == migration.version) {
            *migration = Migration::new(
                migration.version,
                migration.description.clone(),
                migration.migration_type,
                Cow::Borrowed(*sql),
                migration.no_tx,
            );
        }
    }
    migrator
}
