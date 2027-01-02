// SPDX-License-Identifier: Apache-2.0
//! Which index files are given up, and what meets the transaction that does it.
use munarium_core::KernelError;
use munarium_retrieval_pg::{PgRetrieval, Scope};
use munarium_store_pg::{
    artifacts::{ArtifactCatalog, ArtifactState, BindingSlot, NewArtifact},
    index_removals::{erased_files, release, retire, versions_after, Stays},
    search_servers::Gate,
    PgStore,
};
use sqlx::PgPool;
use std::time::Duration;

const KEEP: Duration = Duration::from_secs(48 * 3600);

struct Fixture {
    tenant: String,
    collection: String,
    pool: PgPool,
    catalog: ArtifactCatalog,
    pg: PgRetrieval,
}

async fn fixture() -> Option<Fixture> {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        eprintln!("UNAVAILABLE: requires MUNARIUM_TEST_DATABASE_URL");
        return None;
    };
    let tenant = format!("removals-{}", uuid::Uuid::new_v4().simple());
    let store = PgStore::connect(&url, &tenant).await.unwrap();
    let pool = store.pool().clone();
    let pg = PgRetrieval::new(pool.clone(), &tenant);
    let collection = pg.ensure_collection("notes", "article@1", 0, &[], None);
    let collection = collection.await.unwrap().id;
    Some(Fixture {
        catalog: ArtifactCatalog::new(pool.clone(), &tenant),
        pg,
        pool,
        tenant,
        collection,
    })
}

impl Fixture {
    async fn sql(&self, statement: &str) {
        let statement = statement
            .replace("$tenant", &format!("'{}'", self.tenant))
            .replace("$collection", &format!("'{}'", self.collection));
        sqlx::raw_sql(&statement).execute(&self.pool).await.unwrap();
    }

    /// A version that was active from `since` to `until` days ago and has
    /// the serving artifact `{id}-a` with these parts.
    async fn version(&self, id: &str, since: u32, until: u32, parts: &[&str]) {
        self.sql(&format!(
            "INSERT INTO index_versions (tenant_id, id, shape_ref, manifest, collection_id,
                 built_at, activated_at, deactivated_at, filter_sources_sha256)
             VALUES ($tenant, '{id}', 'article@1', '{{}}', $collection, now() - interval '{since} days',
                 now() - interval '{since} days', now() - interval '{until} days', 'x')"
        ))
        .await;
        let artifact = format!("{id}-a");
        self.artifact(id, &artifact, parts).await.unwrap();
        self.catalog
            .bind_new(id, BindingSlot::Serving, &artifact, "test", None)
            .await
            .unwrap();
        self.age().await;
    }

    async fn artifact(&self, version: &str, id: &str, parts: &[&str]) -> munarium_core::Result<()> {
        let parts = parts.iter().map(|part| {
            let version = part.split_once('-').unwrap().0;
            (version.to_owned(), part.to_string())
        });
        let parts: Vec<_> = parts.collect();
        let bits = ["parts.v1"];
        let bits = if parts.is_empty() { &[] } else { &bits[..] };
        self.catalog
            .insert_sealed(&NewArtifact {
                index_version_id: version.into(),
                artifact_id: id.into(),
                engine_id: "tantivy".into(),
                format_version: 1,
                artifact_uri: format!("file://indexes/{version}/{id}"),
                artifact_plan: serde_json::json!({"envelope": {"feature_bits": bits}}),
                artifact_plan_sha256: "p".repeat(64),
                artifact_manifest: serde_json::json!({}),
                bytes_len: 7,
                file_count: 1,
                built_by: None,
                attempt_id: None,
                parts,
            })
            .await?;
        self.catalog.mark_verified(version, id, "test").await
    }

    /// Everything of this tenant happened ten days earlier.
    async fn age(&self) {
        self.sql(
            "UPDATE index_artifacts SET created_at = now() - interval '10 days',
                    verified_at = now() - interval '10 days' WHERE tenant_id = $tenant;
             UPDATE index_artifact_binding_events SET occurred_at = now() - interval '10 days'
              WHERE tenant_id = $tenant",
        )
        .await;
    }

    async fn retire(&self, version: &str) -> u64 {
        retire(&self.pool, &self.tenant, version, KEEP)
            .await
            .unwrap()
    }

    async fn state(&self, version: &str, artifact: &str) -> ArtifactState {
        let row = self.catalog.artifact(version, artifact).await.unwrap();
        row.unwrap().state
    }
}

fn message<T: std::fmt::Debug>(result: munarium_core::Result<T>) -> String {
    match result.unwrap_err() {
        KernelError::InvalidInput(message) => message,
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn only_what_nothing_needs_is_given_up() {
    let Some(f) = fixture().await else { return };
    f.version("old", 40, 30, &[]).await;
    f.version("before", 30, 20, &[]).await;
    f.version("recent", 20, 1, &[]).await;
    f.version("active", 1, 0, &[]).await;
    f.sql("UPDATE index_versions SET active = true WHERE tenant_id = $tenant AND id = 'active'")
        .await;
    // A shape is a scope of its own, with its own version to go back to.
    f.version("shaped", 40, 30, &[]).await;
    f.version("shape", 30, 20, &[]).await;
    f.sql(
        "UPDATE index_versions SET collection_id = NULL
          WHERE tenant_id = $tenant AND id IN ('shaped', 'shape')",
    )
    .await;

    for version in ["before", "recent", "active", "shape"] {
        assert_eq!(
            f.retire(version).await,
            u64::from(version == "before"),
            "{version}"
        );
    }
    for version in ["old", "shaped"] {
        assert_eq!(f.retire(version).await, 1, "{version}");
        assert_eq!(f.retire(version).await, 0, "{version} a second time");
        let bound = f.catalog.binding(version, BindingSlot::Serving).await;
        assert!(bound.unwrap().is_none());
        let events = f.catalog.binding_events(version).await.unwrap();
        assert!(events.contains(&("retire".into(), format!("{version}-a"))));
        // An earlier Server and a present one both refuse the old path.
        let again = f.artifact(version, &format!("{version}-a"), &[]).await;
        assert!(message(again).contains("not in state 'sealed'"));
    }

    // Each of these alone keeps a version.
    f.version("used", 40, 31, &[]).await;
    for (add, remove) in [
        (
            "INSERT INTO index_artifact_bindings (tenant_id, index_version_id, slot, artifact_id, generation, selected_by)
             VALUES ($tenant, 'used', 'shadow', 'used-a', 1, 'test')",
            "DELETE FROM index_artifact_bindings WHERE tenant_id = $tenant AND slot = 'shadow'",
        ),
        (
            "INSERT INTO collection_inference_bindings (tenant_id, collection_id, revision, state, provider_config, timeout_ms, prior_index_id, updated_by)
             VALUES ($tenant, $collection, 1, 'bound', 'p', 1, 'used', 'test')",
            "DELETE FROM collection_inference_bindings WHERE tenant_id = $tenant",
        ),
        (
            "INSERT INTO index_version_waits (tenant_id, scope_kind, scope_id, environment_id, index_version_id, activate, listed)
             VALUES ($tenant, 'collection', $collection, 'e', 'used', true, 1)",
            "DELETE FROM index_version_waits WHERE tenant_id = $tenant",
        ),
        // It began while the version was active and can have kept its files.
        (
            "INSERT INTO index_build_attempts (tenant_id, attempt_id, index_version_id, artifact_plan_sha256, mode, state, owner_node_id, lease_expires_at, created_at)
             VALUES ($tenant, 'a', 'active', 'p', 'direct', 'running', 'n', now(), now() - interval '3 days')",
            "DELETE FROM index_build_attempts WHERE tenant_id = $tenant",
        ),
        (
            "INSERT INTO index_build_jobs (tenant_id, job_id, kind, index_version_id, requested_by)
             VALUES ($tenant, 'j', 'rebuild', 'used', 'test')",
            "DELETE FROM index_build_jobs WHERE tenant_id = $tenant",
        ),
    ] {
        f.sql(add).await;
        assert_eq!(f.retire("used").await, 0, "{add}");
        f.sql(remove).await;
    }
    // A collection that is always being built still gives up its old files.
    f.sql(
        "INSERT INTO index_build_jobs (tenant_id, job_id, kind, scope_kind, scope_id, state, claimed_at, requested_by)
         VALUES ($tenant, 'j', 'direct', 'collection', $collection, 'running', now() - interval '1 day', 'test')",
    )
    .await;
    // A wait that has ended keeps nothing.
    f.sql(
        "INSERT INTO index_version_waits (tenant_id, scope_kind, scope_id, environment_id, index_version_id, activate, listed, ended_because)
         VALUES ($tenant, 'collection', $collection, 'e', 'used', true, 1, 'test')",
    )
    .await;
    assert_eq!(f.retire("used").await, 1);

    // Dated by a later transaction, so after the commit.
    release(&f.pool, 1_000_000).await.unwrap();
    let dated: Vec<(String, bool, i64)> = sqlx::query_as(
        "SELECT artifact_uri, released_at > added_at, bytes_len FROM index_artifact_removals
          WHERE tenant_id = $1 ORDER BY artifact_id",
    )
    .bind(&f.tenant)
    .fetch_all(&f.pool)
    .await
    .unwrap();
    assert_eq!(dated.len(), 4);
    assert!(dated.contains(&("file://indexes/old/old-a".into(), true, 7)));
    assert!(dated.iter().all(|(_, later, _)| *later));
    let left = versions_after(&f.pool, (&f.tenant, ""), 2).await.unwrap();
    let left: Vec<_> = left.iter().map(|(tenant, id)| (&**tenant, &**id)).collect();
    assert_eq!(left, [(&*f.tenant, "active"), (&*f.tenant, "recent")]);
}

#[tokio::test]
async fn a_part_stays_while_an_index_in_use_lists_it() {
    let Some(f) = fixture().await else { return };
    f.version("v1", 50, 40, &[]).await;
    f.version("v2", 40, 30, &["v1-a"]).await;
    f.version("v3", 30, 20, &["v2-a"]).await;
    f.version("v4", 20, 10, &[]).await;
    f.version("v5", 10, 0, &[]).await;
    f.sql("UPDATE index_versions SET active = true WHERE tenant_id = $tenant AND id = 'v3'")
        .await;

    // `v2` can no longer be searched, but its artifact is a part of `v3`,
    // which lists all that it needs. So it does not hold its own part.
    assert_eq!(f.retire("v1").await, 0);
    assert_eq!(f.retire("v2").await, 0);
    let bound = f.catalog.binding("v2", BindingSlot::Serving).await;
    assert!(bound.unwrap().is_none());
    assert_eq!(f.state("v2", "v2-a").await, ArtifactState::Verified);
    assert_eq!(f.retire("v1").await, 1);

    // What lists the part is neither made nor bound again.
    let sealed = f.artifact("v5", "v5-b", &["v1-a", "v2-a"]).await;
    assert!(message(sealed).contains("1 of 2 parts"));
    let slot = BindingSlot::Staged;
    let bound = f.catalog.bind_new("v2", slot, "v2-a", "test", None).await;
    assert!(message(bound).contains("1 of 1 parts"));

    // Its artifact is still there, but searches have no way to `v2`.
    f.sql(
        "INSERT INTO retrieval_rollout (tenant_id, scope_kind, scope_id, serving, changed_by)
         VALUES ($tenant, 'collection', $collection, 'datastore', 'test')",
    )
    .await;
    let back =
        f.pg.activate_collection_index_cas(&f.collection, "v2", Some("v3"));
    assert!(message(back.await).contains("no longer kept"));
}

#[tokio::test]
async fn a_part_of_a_held_version_waits_for_its_hold() {
    let Some(f) = fixture().await else { return };
    f.version("older", 40, 30, &[]).await;
    f.version("held", 30, 20, &["older-a"]).await;
    for version in ["older", "held"] {
        f.sql(&format!(
            "INSERT INTO index_filter_sources (tenant_id, index_version_id, source_id, source_path, media_type, source_hash)
             VALUES ($tenant, '{version}', 'doc', 'p', 'm', 'a')"
        ))
        .await;
    }
    f.sql(
        "INSERT INTO source_retention (tenant_id, source_id, path, hold, denied, cleanup_state)
         VALUES ($tenant, 'doc', 'notes/doc', true, true, 'pending')",
    )
    .await;
    // The newer version keeps this content, but it lists the file of `older`.
    assert_eq!(f.retire("older").await, 0);
    let files = erased_files(&f.pool, &f.tenant, "older").await.unwrap();
    assert_eq!(files[0].stays, Stays::Hold, "{files:?}");
}

#[tokio::test]
async fn a_hold_keeps_each_content_once_and_an_erasure_ends_the_way_back() {
    let Some(f) = fixture().await else { return };
    // `changed` and `same` recorded their documents, the older ones did not.
    for (version, since, digest, recorded) in [
        ("first", 60, "a", false),
        ("second", 50, "a", false),
        ("changed", 40, "b", true),
        ("same", 30, "b", true),
        ("last", 20, "c", true),
    ] {
        f.version(version, since, since - 10, &[]).await;
        let table = match recorded {
            true => format!(
                "INSERT INTO index_filter_sources (tenant_id, index_version_id, source_id, source_path, media_type, source_hash)
                 VALUES ($tenant, '{version}', 'doc', 'p', 'm', '{digest}')"
            ),
            false => format!(
                "INSERT INTO collection_chunks (tenant_id, collection_id, index_version_id, chunk_id, source_id, source_hash, ordinal, text)
                 VALUES ($tenant, $collection, '{version}', 'doc#0', 'doc', '{digest}', 0, 't');
                 UPDATE index_versions SET filter_sources_sha256 = NULL WHERE tenant_id = $tenant AND id = '{version}'"
            ),
        };
        f.sql(&table).await;
    }
    f.version("gone", 70, 65, &[]).await;
    f.sql(
        "UPDATE index_versions SET filter_sources_sha256 = NULL WHERE tenant_id = $tenant AND id = 'gone';
         INSERT INTO source_retention (tenant_id, source_id, path, hold, denied, cleanup_state)
         VALUES ($tenant, 'doc', 'notes/doc', true, true, 'pending')",
    )
    .await;
    // `gone` can have had the document. Nothing says it any more.
    f.sql("UPDATE index_versions SET active = true WHERE tenant_id = $tenant AND id = 'last'")
        .await;
    let stays = async |version: &str| {
        let files = erased_files(&f.pool, &f.tenant, version).await.unwrap();
        let [file] = &files[..] else {
            panic!("{version}: {files:?}")
        };
        let known = (version != "gone").then(|| vec!["doc".to_owned()]);
        assert_eq!(file.documents, known, "{version}");
        file.stays
    };
    // No newer version has the content of `last` or the unknown one of `gone`.
    for version in ["gone", "second", "same", "last"] {
        assert_eq!(stays(version).await, Stays::Hold, "{version}");
    }
    assert_eq!(stays("first").await, Stays::Old);
    for (version, given_up) in [
        ("gone", 0),
        ("first", 1),
        ("second", 0),
        ("changed", 1),
        ("same", 0),
        ("last", 0),
    ] {
        assert_eq!(f.retire(version).await, given_up, "{version}");
    }
    // Without the hold the erasure counts, also for the last active version.
    assert_eq!(stays("first").await, Stays::GivenUp);
    f.sql("UPDATE source_retention SET hold = false WHERE tenant_id = $tenant")
        .await;
    assert_eq!(stays("last").await, Stays::Active);
    f.sql("UPDATE index_versions SET active = false WHERE tenant_id = $tenant")
        .await;
    for version in ["gone", "second", "same", "last"] {
        assert_eq!(f.retire(version).await, 1, "{version}");
    }
}

/// Every one of these looked at the version before and comes to its lock
/// while the version is being retired.
#[tokio::test]
async fn what_meets_a_retirement_sees_it() {
    let Some(f) = fixture().await else { return };
    f.version("meets", 40, 30, &[]).await;
    f.version("before", 30, 20, &[]).await;
    // `meets` has no passages: it records no list of documents and has no chunk.
    f.sql("UPDATE index_versions SET filter_sources_sha256 = NULL WHERE tenant_id = $tenant AND id = 'meets'")
        .await;
    f.artifact("meets", "meets-b", &[]).await.unwrap();
    let staged = f
        .catalog
        .bind_new("meets", BindingSlot::Staged, "meets-b", "test", None);
    staged.await.unwrap();
    f.age().await;
    f.sql(
        "INSERT INTO retrieval_rollout (tenant_id, scope_kind, scope_id, serving, changed_by)
         VALUES ($tenant, 'collection', $collection, 'datastore', 'test')",
    )
    .await;

    // The retirement has the version and waits for one of its artifacts.
    let mut reader = f.pool.begin().await.unwrap();
    sqlx::query(
        "SELECT FROM index_artifacts WHERE tenant_id = $1 AND artifact_id = 'meets-b' FOR SHARE",
    )
    .bind(&f.tenant)
    .execute(&mut *reader)
    .await
    .unwrap();
    let retiring = {
        let (pool, tenant) = (f.pool.clone(), f.tenant.clone());
        tokio::spawn(async move { retire(&pool, &tenant, "meets", KEEP).await.unwrap() })
    };
    let free =
        "SELECT 1 FROM index_versions WHERE tenant_id = $1 AND id = 'meets' FOR SHARE SKIP LOCKED";
    let held = async {
        while sqlx::query_scalar::<_, i32>(free)
            .bind(&f.tenant)
            .fetch_optional(&f.pool)
            .await
            .unwrap()
            .is_some()
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(30), held)
        .await
        .unwrap();

    let gate = Gate {
        environment: "e".into(),
        stale_after: 60.0,
        listed: 1,
        whole: false,
        lists: Vec::new(),
    };
    let scope = Scope::Collection(&f.collection);
    let (bound, promoted, activated, waited, ()) = tokio::join!(
        f.catalog
            .bind_new("meets", BindingSlot::Shadow, "meets-b", "test", None),
        f.catalog.promote_staged("meets", 1, 1, "test", None),
        f.pg.activate_collection_index_cas(&f.collection, "meets", None),
        f.pg.open_on_search_servers(&gate, scope, "meets"),
        async {
            tokio::time::sleep(Duration::from_millis(300)).await;
            reader.rollback().await.unwrap();
        },
    );
    assert_eq!(retiring.await.unwrap(), 2);
    assert!(message(bound).contains("retired"));
    assert!(message(promoted).contains("no staged binding"));
    assert!(message(activated).contains("no longer kept"));
    let waited = message(waited);
    assert!(waited.contains("no serving binding"), "{waited}");
    // Nothing can be built from PostgreSQL, so nothing advises it.
    let anew = munarium_store_pg::index_removals::BUILD_A_NEW_VERSION;
    assert!(waited.contains(anew), "{waited}");

    // The other way round, the retirement leaves the version alone.
    f.version("later", 40, 31, &[]).await;
    let mut binding = f.pool.begin().await.unwrap();
    munarium_store_pg::index_removals::lock_version(&mut binding, &f.tenant, "later")
        .await
        .unwrap();
    assert_eq!(f.retire("later").await, 0);
    binding.rollback().await.unwrap();
    assert_eq!(f.retire("later").await, 1);
}
