// SPDX-License-Identifier: Apache-2.0
use axum::extract::State;
use axum::http::{header, HeaderMap, HeaderValue};
use munarium_retrieval::mirror::{LocalStoreFactory, MirrorContext, VectorPolicy};
use munarium_store_pg::{artifacts::ArtifactCatalog, attempts::BuildAttempts};
use serde_json::{json, Value};

use super::*;

const SHAPE: &str = "apiVersion: munarium.ioka.io/v1\nkind: Shape\n";

async fn enqueue(
    state: &Arc<AppState>,
    tenant: &str,
    collection: &str,
    params: Value,
) -> ApiResult<BuildJob> {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::AUTHORIZATION,
        HeaderValue::from_static("Bearer fixture-token"),
    );
    let mut body = json!({"kind": "direct", "collection_id": collection});
    if let Some(limit) = params.get("max_chars") {
        body["max_chars"] = limit.clone();
    }
    let request = serde_json::from_value(body).unwrap();
    let response = enqueue_job(
        State(state.clone()),
        headers,
        None,
        crate::rest::ProblemJson(request),
    )
    .await?;
    Ok(BuildJobs::new(state.pg_pool().unwrap().clone())
        .get(tenant, &response.0.job_id)
        .await
        .unwrap()
        .unwrap())
}

#[tokio::test]
async fn shape_and_queued_recipes_select_exact_only_on_opt_in() {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        eprintln!("SKIPPED: MUNARIUM_TEST_DATABASE_URL is unset");
        return;
    };
    let tenant = format!("ix3-job-{}", uuid::Uuid::new_v4().simple());
    let state = crate::providers_api::usage_tests::test_state_with_auth(
        Some(url),
        crate::config::AuthMode::Static(vec![(
            "fixture-token".into(),
            tenant.clone(),
            "rw".into(),
        )]),
    )
    .await;
    let retrieval = state.retrieval_for(&tenant).unwrap();
    for (name, spec) in [
        ("legacy", "{}"),
        ("exact", "{strategy: 'exact@1', max_chars: 64}"),
        ("inert", "{strategy: 'unknown@1', max_chars: 32}"),
    ] {
        let yaml =
            format!("{SHAPE}metadata: {{name: {name}, version: 1}}\nspec:\n  chunking: {spec}\n");
        crate::runbooks_api::op_apply_shape(&state, &tenant, &yaml, None, None)
            .await
            .unwrap();
    }
    for limit in ["fifteen", "15", "16.5"] {
        let yaml = format!("{SHAPE}metadata: {{name: bad, version: 1}}\nspec:\n  chunking: {{strategy: 'exact@1', max_chars: {limit}}}\n");
        assert!(matches!(
            crate::runbooks_api::op_apply_shape(&state, &tenant, &yaml, None, None).await,
            Err(KernelError::InvalidInput(_))
        ));
    }
    for (shape, expected_limit, exact) in [
        ("legacy@1", 2000, false),
        ("exact@1", 64, true),
        ("inert@1", 32, false),
    ] {
        let (configured, limit) =
            crate::runbooks_api::shape_build_recipe(&state, &tenant, shape, retrieval.clone());
        assert_eq!(limit, expected_limit);
        assert_eq!(
            configured
                .reference()
                .extractor_version()
                .contains("|exact@1|"),
            exact
        );
    }
    let mut jobs = Vec::new();
    for (shape, name, exact) in [("legacy@1", "legacy", false), ("exact@1", "exact", true)] {
        let col = retrieval
            .ensure_collection(name, shape, 0, &[], None)
            .await
            .unwrap();
        let (id, _, _) = retrieval
            .put_source(
                "",
                "text/markdown",
                &format!("{name}.md"),
                Some(shape),
                b"Fictional harbor roster.",
            )
            .await
            .unwrap();
        retrieval.bind_source(&col.id, &id, None).await.unwrap();
        if exact {
            assert!(enqueue(&state, &tenant, &col.id, json!({"max_chars":15}))
                .await
                .is_err());
        }
        let job = enqueue(&state, &tenant, &col.id, json!({})).await.unwrap();
        assert_eq!(
            job.params.get("chunker").and_then(Value::as_str),
            exact.then_some("exact@1")
        );
        assert_eq!(
            job.params.get("max_chars").and_then(Value::as_u64),
            exact.then_some(64)
        );
        let (configured, limit, selected) = job_build_recipe(retrieval.clone(), &job).unwrap();
        assert_eq!((limit, selected), (if exact { 64 } else { 400 }, exact));
        assert_eq!(
            configured
                .reference()
                .extractor_version()
                .contains("|exact@1|"),
            exact
        );
        let mut enrolled = job.clone();
        enrolled.params["recipe"] = json!(munarium_retrieval::REUSE_RECIPE_VERSION);
        let (configured, _, _) = job_build_recipe(retrieval.clone(), &enrolled).unwrap();
        assert!(configured.reference().extraction_reuse_enabled());
        let (configured, _, _) = job_build_recipe(configured, &job).unwrap();
        assert!(!configured.reference().extraction_reuse_enabled());
        enrolled.params["recipe"] = json!("future@1");
        assert!(matches!(
            job_build_recipe(retrieval.clone(), &enrolled),
            Err(KernelError::InvalidInput(_))
        ));

        let (runbook_build, runbook_limit) = crate::runbooks_api::shape_build_recipe(
            &state,
            &tenant,
            shape,
            retrieval.clone().with_extraction_reuse(true),
        );
        let built = runbook_build
            .build_collection_index(&col.id, runbook_limit, 0, false)
            .await
            .unwrap();
        assert_eq!(
            built.manifest["recipe"],
            munarium_retrieval::REUSE_RECIPE_VERSION
        );
        assert_eq!(built.manifest["max_chars"], if exact { 64 } else { 2000 });
        jobs.push((name, job));
    }
    for params in [
        json!({"chunker": "unknown@1", "max_chars":64}),
        json!({"chunker": null,"max_chars":64}),
        json!({"chunker": "exact@1"}),
        json!({"chunker": "exact@1", "max_chars":"64"}),
        json!({"chunker": "exact@1", "max_chars":24.5}),
        json!({"chunker": "exact@1", "max_chars":15}),
    ] {
        let mut forged = jobs[1].1.clone();
        forged.params = params;
        assert!(matches!(
            job_build_recipe(retrieval.clone(), &forged),
            Err(KernelError::InvalidInput(_))
        ));
    }

    let artifacts = tempfile::tempdir().unwrap();
    let stage = tempfile::tempdir().unwrap();
    let pool = state.pg_pool().unwrap();
    let context = MirrorContext {
        catalog: ArtifactCatalog::new(pool.clone(), &tenant),
        attempts: BuildAttempts::new(pool.clone(), &tenant),
        stores: Arc::new(LocalStoreFactory::new(artifacts.path())),
        node_id: "ix3-job".into(),
        staging_root: stage.path().to_path_buf(),
        artifact_prefix: "v1".into(),
        tenant_path_hash: "job".into(),
        faults: None,
        observer: None,
        vector_policy: VectorPolicy {
            approx_threshold: None,
        },
        job_fence: None,
        job_signal: None,
        publication_damage: None,
    };
    for (name, job) in jobs {
        let result = execute_direct_job(
            &state,
            &job,
            job.scope_id.as_deref().unwrap(),
            &context,
            None,
        )
        .await
        .unwrap();
        assert_eq!(result["committed"], true);
        if name == "exact" {
            assert_eq!(result["location_coverage"]["status"], "complete");
            assert_eq!(result["location_coverage"]["located_chunks"], 1);
            let id = result["index_version_id"].as_str().unwrap();
            munarium_store_pg::source_retention::change(pool, &tenant, "exact.md", "deny")
                .await
                .unwrap();
            assert_eq!(
                committed_location_coverage(&retrieval, id).await,
                json!({"status":"unavailable","reason":"scope_unreadable"})
            );
            assert!(retrieval.reference().index_version_by_id(id).await.is_ok());
        } else {
            assert!(result.get("location_coverage").is_none());
        }
    }
}
