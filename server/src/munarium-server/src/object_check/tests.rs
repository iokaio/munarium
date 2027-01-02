// SPDX-License-Identifier: Apache-2.0
use super::*;
use munarium_core::sources::SourceStore;
use munarium_store_objects::ObjectSourceStore;
use sha2::{Digest, Sha256};
use std::path::Path;

fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn args(text: &str) -> Vec<String> {
    text.split_whitespace().map(String::from).collect()
}

/// A check over a folder. The pool connects only if a test needs rows.
fn check(pool: PgPool, root: &Path, mode: Mode) -> Arc<Check> {
    let config = SourceStoreConfig::File {
        root: root.to_str().unwrap().into(),
    };
    let place = || Place::originals(&config, &pool).unwrap();
    Arc::new(Check {
        mode,
        parallelism: 2,
        originals: place(),
        database: Place::Database(PgSourceStore::new(pool.clone())),
        database_reads: Semaphore::new(1),
        search_artifacts: Some(place()),
        pool: pool.clone(),
    })
}

fn no_database() -> PgPool {
    sqlx::postgres::PgPoolOptions::new()
        .connect_lazy("postgres://nobody@127.0.0.1:1/none")
        .unwrap()
}

fn row(path: &str, bytes: &[u8]) -> NamedObject {
    NamedObject {
        tenant: "demo".into(),
        id: "src-1".into(),
        part: String::new(),
        path: path.into(),
        sha256: sha(bytes),
        bytes_len: bytes.len() as i64,
        backend: Some("file".into()),
        released: None,
        awaited: false,
        manifest: None,
    }
}

#[test]
fn an_unknown_flag_or_mode_is_refused() {
    let ok = Request::parse(&args("--mode digest --report r --parallelism 3")).unwrap();
    assert_eq!((ok.mode, ok.parallelism), (Mode::Digest, 3));
    assert!(Request::parse(&args("--mode presence --report r")).is_some());
    for bad in [
        "",
        "--report r",
        "--mode presence",
        "--mode quick --report r",
        "--mode digest --report r --parallelism 0",
        "--mode digest --report r --tenant demo",
    ] {
        assert!(Request::parse(&args(bad)).is_none(), "{bad}");
    }
}

#[test]
fn a_missing_directory_is_a_setting_error_and_is_not_created() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("unmounted");
    let config = SourceStoreConfig::File {
        root: root.to_str().unwrap().into(),
    };
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _in = rt.enter();
    assert!(Place::originals(&config, &no_database()).is_err());
    assert!(!root.exists());
}

#[tokio::test]
async fn each_state_of_an_original_has_its_own_verdict() {
    let dir = tempfile::tempdir().unwrap();
    let quick = check(no_database(), dir.path(), Mode::Presence);
    let full = check(no_database(), dir.path(), Mode::Digest);
    let key = SourceKey::new("demo", "a.txt", "").unwrap();
    let store = ObjectSourceStore::local(dir.path().to_str().unwrap()).unwrap();
    store.put(&key, "text/plain", b"right").await.unwrap();

    let named = row("a.txt", b"right");
    let original = Kind::Original;
    let present = Verdict::Present(5);
    assert_eq!(quick.look(original, &named, None).await, present);
    assert_eq!(full.look(original, &named, None).await, present);

    // Equal size: only the digest mode sees it.
    let other = row("a.txt", b"wrong");
    assert_eq!(quick.look(original, &other, None).await, present);
    assert_eq!(
        full.look(original, &other, None).await,
        Verdict::WrongDigest {
            want: sha(b"wrong"),
            found: sha(b"right")
        }
    );
    assert_eq!(
        quick.look(original, &row("a.txt", b"longer"), None).await,
        Verdict::WrongSize { want: 6, found: 5 }
    );

    let mut gone = row("gone.txt", b"right");
    assert_eq!(quick.look(original, &gone, None).await, Verdict::Missing);
    gone.awaited = true;
    let awaited = quick.look(Kind::Evidence, &gone, None).await;
    assert_eq!(awaited, Verdict::NeverArrived);
    gone.released = Some("erased".into());
    for check in [&quick, &full] {
        assert_eq!(
            check.look(original, &gone, None).await,
            Verdict::NotRequired("erased".into())
        );
        // There again, whatever its bytes are.
        let mut back = row("a.txt", b"wrong");
        back.released = Some("erased".into());
        assert_eq!(
            check.look(original, &back, None).await,
            Verdict::NotErased(5)
        );
    }
    // A denial alone removes nothing from an object store.
    let mut denied = row("a.txt", b"right");
    denied.released = Some("denied".into());
    assert_eq!(quick.look(original, &denied, None).await, present);
    denied.path = "gone.txt".into();
    assert_eq!(
        quick.look(original, &denied, None).await,
        Verdict::NotRequired("denied".into())
    );
    // A reason to be absent does not excuse other bytes.
    denied.path = "a.txt".into();
    denied.bytes_len = 6;
    assert!(quick.look(original, &denied, None).await.is_loss());
    let mut elsewhere = row("a.txt", b"right");
    elsewhere.backend = Some("s3".into());
    assert_eq!(
        quick.look(original, &elsewhere, None).await,
        Verdict::NotCheckable("other-store")
    );
}

fn artifact(components: serde_json::Value) -> NamedObject {
    let manifest = serde_json::json!({
        "manifest_version": 1, "format_version": 1,
        "build_spec_sha256": "b", "artifact_plan_sha256": "p",
        "engines": [], "components": components, "range_map": null,
        "counts": {"chunks": 1, "documents": 1, "terms": 1},
        "reader": {"min_version": 1, "max_version": 1, "required_features": []},
        "probes": []
    });
    NamedObject {
        id: "idx2-a".into(),
        part: "art".into(),
        path: "v1/t/collection/c/idx2-a/art".into(),
        backend: None,
        manifest: Some(manifest),
        ..row("", b"")
    }
}

#[tokio::test]
async fn every_component_and_the_manifest_of_a_search_artifact_are_looked_at() {
    let dir = tempfile::tempdir().unwrap();
    let component = |path: &str, bytes: &[u8]| {
        serde_json::json!({"path": path, "purpose": "records",
            "bytes_len": bytes.len(), "sha256": sha(bytes), "required": true})
    };
    let mut named = artifact(serde_json::json!([
        component("records/a.bin", b"aaa"),
        component("records/b.bin", b"bbb"),
    ]));
    let parsed: ArtifactManifest = serde_json::from_value(named.manifest.clone().unwrap()).unwrap();
    let manifest = canonical_bytes(&parsed).unwrap();
    named.part = sha(&manifest);
    let base = dir.path().join(&named.path);
    std::fs::create_dir_all(base.join("records")).unwrap();
    std::fs::write(base.join("records/a.bin"), b"aaa").unwrap();
    std::fs::write(base.join(MANIFEST), &manifest).unwrap();

    let check = check(no_database(), dir.path(), Mode::Digest);
    let mut seen = Vec::new();
    for look in expand(Kind::SearchArtifact, named.clone()) {
        let part = look.component.as_ref();
        let verdict = check.look(Kind::SearchArtifact, &look.row, part).await;
        seen.push((part.unwrap().path.clone(), verdict));
    }
    assert_eq!(
        seen,
        [
            ("records/a.bin".into(), Verdict::Present(3)),
            ("records/b.bin".into(), Verdict::Missing),
            (MANIFEST.into(), Verdict::Present(manifest.len() as u64)),
        ]
    );

    // A column that is not the manifest with this ID does not count.
    let mut other = named.clone();
    other.part = sha(b"another manifest");
    assert!(expand(Kind::SearchArtifact, other)[0].component.is_none());

    // An unreadable manifest is one object whose parts nobody knows.
    named.manifest = Some(serde_json::json!({"manifest_version": 9}));
    let looks = expand(Kind::SearchArtifact, named);
    assert_eq!(looks.len(), 1);
    assert_eq!(
        check.look(Kind::SearchArtifact, &looks[0].row, None).await,
        Verdict::NotCheckable("manifest")
    );
    std::fs::remove_file(base.join(MANIFEST)).unwrap();
    assert_eq!(
        check.look(Kind::SearchArtifact, &looks[0].row, None).await,
        Verdict::Missing
    );
}

fn state() -> State {
    let now = chrono::Utc::now();
    State {
        format: 1,
        installation: uuid::Uuid::nil(),
        mode: Mode::Presence,
        originals: "s3://a".into(),
        search_artifacts: None,
        started_at: now,
        updated_at: now,
        finished: false,
        position: None,
        listed_bytes: 0,
        counts: Default::default(),
    }
}

/// The process can end between the list and the state.
#[test]
fn an_interrupted_page_is_counted_and_listed_once() {
    let dir = tempfile::tempdir().unwrap();
    let list = dir.path().join("objects.jsonl");
    let key = |id: &str| RowKey {
        tenant: "demo".into(),
        id: id.into(),
        part: String::new(),
    };
    let page = |id: &str| {
        let mut page = Page::new();
        page.add(Kind::Original, &key(id), None, &Verdict::Missing)
            .unwrap();
        page
    };
    let at = |id: &str| Position {
        kind: Kind::Original,
        row: key(id),
    };
    let mut report = Report::open(dir.path(), state()).unwrap();
    assert!(Report::open(dir.path(), state()).is_err(), "in use");
    report.commit(page("one"), at("one")).unwrap();
    drop(report);
    let first = std::fs::read(&list).unwrap();
    std::fs::write(&list, [first.as_slice(), b"{\"half a li"].concat()).unwrap();

    let mut report = Report::open(dir.path(), state()).unwrap();
    assert_eq!(report.state.position, Some(at("one")));
    report.commit(page("two"), at("two")).unwrap();
    assert_eq!(report.state.losses(), 2);
    report.finish().unwrap();
    drop(report);
    let lines = std::fs::read_to_string(&list).unwrap();
    assert_eq!(
        lines,
        "{\"kind\":\"original\",\"tenant\":\"demo\",\"id\":\"one\",\"result\":\"missing\"}\n\
         {\"kind\":\"original\",\"tenant\":\"demo\",\"id\":\"two\",\"result\":\"missing\"}\n"
    );
    assert!(Report::open(dir.path(), state()).is_err(), "finished");

    let other = tempfile::tempdir().unwrap();
    drop(Report::open(other.path(), state()).unwrap());
    let mut digest = state();
    digest.mode = Mode::Digest;
    assert!(Report::open(other.path(), digest).is_err(), "another mode");
}

/// Nothing is lost, so only the exit status tells the operator to act.
#[test]
fn erased_objects_that_are_there_again_need_action() {
    let mut state = state();
    let key = RowKey::default();
    let mut page = Page::new();
    let verdict = Verdict::NotErased(5);
    page.add(Kind::Evidence, &key, None, &verdict).unwrap();
    let at = Position {
        kind: Kind::Evidence,
        row: key,
    };
    assert_eq!(outcome(&state), 0);
    let dir = tempfile::tempdir().unwrap();
    let mut report = Report::open(dir.path(), state.clone()).unwrap();
    report.commit(page, at).unwrap();
    state = report.state.clone();
    drop(report);
    assert_eq!((outcome(&state), state.losses()), (3, 0));
    let list = std::fs::read_to_string(dir.path().join("objects.jsonl")).unwrap();
    assert!(
        list.contains("\"result\":\"not-erased\",\"found_bytes\":5"),
        "{list}"
    );
}

/// Two tenants with the same names, every right to be absent, one loss of
/// each kind, and a check that goes on behind its first page.
#[tokio::test]
#[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
async fn a_restored_catalog_is_compared_with_the_store() {
    let (_db, cfg) = crate::datastore_jobs::drain_tests::isolated_postgres()
        .await
        .unwrap();
    let url = cfg.database_url.as_deref().unwrap();
    let db = munarium_store_pg::PgStore::connect(url, "demo")
        .await
        .unwrap();
    let pool = db.pool();
    let files = tempfile::tempdir().unwrap();
    let store = ObjectSourceStore::local(files.path().to_str().unwrap()).unwrap();
    let hash = sha(b"hello");
    for (tenant, name, stored, denied, hold) in [
        ("demo", "there", true, false, false),
        ("demo", "gone", false, false, false),
        ("demo", "denied", false, true, false),
        ("demo", "denied-and-held", false, true, true),
        ("other", "there", true, false, false),
        ("other", "gone", true, false, false),
    ] {
        let key = SourceKey::new(tenant, name, &hash).unwrap();
        if stored {
            store.put(&key, "text/plain", b"hello").await.unwrap();
        }
        sqlx::query(
            "INSERT INTO sources(tenant_id,source_id,filename,content_hash,media_type,blob_uri,
                storage_backend,bytes_len) VALUES($1,$2,$3,$4,'text/plain','file:test','file',5)",
        )
        .bind(tenant)
        .bind(key.source_id())
        .bind(name)
        .bind(&hash)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO source_retention(tenant_id,source_id,path,denied,hold)
             SELECT $1,$2,$3,$4,$5 WHERE $4 OR $5",
        )
        .bind(tenant)
        .bind(key.source_id())
        .bind(name)
        .bind(denied)
        .bind(hold)
        .execute(pool)
        .await
        .unwrap();
    }
    for (id, state, expires, hold, stored) in [
        ("ev-there", "committed", None, false, true),
        ("ev-gone", "committed", None, false, false),
        ("ev-expired", "committed", Some("2020-01-01Z"), false, false),
        ("ev-held", "committed", Some("2020-01-01Z"), true, false),
        ("ev-purged", "purged", None, false, false),
        ("ev-purged-and-back", "purged", None, false, true),
        ("ev-awaited", "pending", None, false, false),
    ] {
        let key = SourceKey::new("demo", &format!("evidence/{id}"), &hash).unwrap();
        if stored {
            store.put(&key, "text/plain", b"hello").await.unwrap();
        }
        sqlx::query(
            "INSERT INTO evidence_artifacts(tenant_id,evidence_id,state,manifest,domain_key,
                logical_result_hash,artifact_hash,bytes_len,media_type,kind,access_level,
                expires_at,legal_hold,blob_path)
             VALUES('demo',$1,$2,'{}',$1,'b',$3,5,'text/plain','text',0,$4::timestamptz,$5,$6)",
        )
        .bind(id)
        .bind(state)
        .bind(format!("sha256:{hash}"))
        .bind(expires)
        .bind(hold)
        .bind(&key.path)
        .execute(pool)
        .await
        .unwrap();
    }
    // The object of an erased row that a live row names too.
    sqlx::query(
        "INSERT INTO evidence_artifacts(tenant_id,evidence_id,state,manifest,domain_key,
            logical_result_hash,artifact_hash,bytes_len,media_type,kind,access_level,
            purged_at,blob_path)
         SELECT tenant_id,'ev-purged-and-shared','purged',manifest,'ev-purged-and-shared',
            logical_result_hash,artifact_hash,bytes_len,media_type,kind,access_level,
            now(),blob_path
           FROM evidence_artifacts WHERE tenant_id='demo' AND evidence_id='ev-there'",
    )
    .execute(pool)
    .await
    .unwrap();

    let reader = rows::connect(url, 2).await.unwrap();
    assert!(
        sqlx::query("DELETE FROM sources")
            .execute(&reader)
            .await
            .is_err(),
        "the connections of the check refuse writes"
    );
    let mut check = check(reader, files.path(), Mode::Digest);
    // One look at once makes pages of 16 rows; the key order is the order of
    // the IDs, so both kinds come whole and in the same order each time.
    Arc::get_mut(&mut check).unwrap().parallelism = 1;
    let dir = tempfile::tempdir().unwrap();
    let state = match check.clone().walk(dir.path().join("first")).await {
        Ok(state) => state,
        Err(Stop(_, why)) => panic!("{why}"),
    };
    let original = &state.counts[&Kind::Original];
    assert_eq!((original.present, original.missing), (3, 2));
    assert_eq!(original.not_required, [("denied".to_string(), 1)].into());
    let evidence = &state.counts[&Kind::Evidence];
    assert_eq!((evidence.present, evidence.missing), (1, 2));
    assert_eq!(evidence.never_arrived, 1);
    assert_eq!(
        evidence.not_required,
        [("erased".to_string(), 2), ("expired".to_string(), 1)].into()
    );
    assert_eq!(evidence.not_erased, 1);
    assert_eq!(outcome(&state), 1);

    let list = std::fs::read_to_string(dir.path().join("first/objects.jsonl")).unwrap();
    assert_eq!(list.lines().count(), 10);
    let back: Vec<_> = list.lines().filter(|l| l.contains("not-erased")).collect();
    assert_eq!(back.len(), 1, "{list}");
    assert!(back[0].contains("\"ev-purged-and-back\""), "{list}");
    // No line for what is there, and no file name of an original.
    for name in ["there", "gone", "denied-and-held", "ev-there"] {
        assert!(!list.contains(&format!("\"{name}\"")), "{list}");
    }

    // The next page starts behind a row, also across two tenants.
    let all = rows::page(&check.pool, Kind::Original, &RowKey::default(), 100)
        .await
        .unwrap();
    assert_eq!(all.len(), 6);
    let rest = rows::page(&check.pool, Kind::Original, &all[3].key(), 100)
        .await
        .unwrap();
    assert_eq!(rest, all[4..]);
    let one = rows::again(&check.pool, Kind::Original, &all[3].key()).await;
    assert_eq!(one.unwrap().as_ref(), Some(&all[3]));
    check.pool.close().await;
    pool.close().await;
}
