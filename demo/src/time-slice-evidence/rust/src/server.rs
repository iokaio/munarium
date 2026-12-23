// SPDX-License-Identifier: Apache-2.0
use std::{collections::BTreeMap, fs, path::Path, time::Duration};

use anyhow::{Context, Result, bail, ensure};
use munarium_client::server_api::{ApiRequest, ServerApiClient};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::time::{sleep, timeout};

use crate::evidence::EvidencePointer;

pub const COLLECTION: &str = "workshop-evidence";
const PROVIDER: &str = "workshop-lens";

fn asset(name: &str) -> Result<ApiRequest> {
    Ok(ApiRequest {
        body: fs::read(Path::new("/fixtures/assets").join(format!("{name}.yaml")))?,
        content_type: "text/yaml".to_owned(),
        ..ApiRequest::default()
    })
}

fn field<'a>(object: &'a Value, key: &str) -> Result<&'a str> {
    object[key]
        .as_str()
        .with_context(|| format!("Missing {key}"))
}

async fn wait_for_run(server: &ServerApiClient, id: &str, expected: &str) -> Result<Value> {
    timeout(Duration::from_secs(180), async {
        loop {
            let status: Value = server
                .get_run(ApiRequest::default().with_path("run_id", id))
                .await?
                .json()?;
            let state = field(&status, "state")?;
            if state == expected {
                return Ok(status);
            }
            ensure!(
                !matches!(state, "done" | "failed" | "cancelled"),
                "Run {id} reached {state} before {expected}"
            );
            sleep(Duration::from_secs(1)).await;
        }
    })
    .await
    .with_context(|| format!("Run {id} did not reach {expected}"))?
}

pub async fn build_hash(server: &ServerApiClient) -> Result<()> {
    server.apply_shape(asset("shape")?).await?;
    server.apply_runbook(asset("runbook")?).await?;
    let run: Value = server
        .run_runbook(ApiRequest::default().with_path("name", COLLECTION))
        .await?
        .json()?;
    let id = field(&run, "run_id")?;
    let status = wait_for_run(server, id, "awaiting_approval").await?;
    let steps = status["steps"].as_array().context("Missing run steps")?;
    let resolved = steps
        .iter()
        .find(|step| step["name"] == format!("resolveSources:{COLLECTION}"))
        .context("Missing source resolution step")?;
    ensure!(
        resolved["detail"]["sources"] == 6
            && resolved["detail"]["missing_declared_hashes"]
                .as_array()
                .is_some_and(Vec::is_empty),
        "Expected four slices and both policies to resolve before cutover"
    );
    let approvals: Vec<_> = steps
        .iter()
        .filter(|step| step["state"] == "awaiting_approval")
        .collect();
    let [approval] = approvals.as_slice() else {
        bail!("Expected exactly one pending approval");
    };
    ensure!(
        approval["name"] == format!("cutover:{COLLECTION}"),
        "Unexpected pending cutover"
    );
    for name in ["buildIndex", "verify"] {
        ensure!(
            steps
                .iter()
                .any(|step| step["name"] == format!("{name}:{COLLECTION}")
                    && step["state"] == "done"),
            "Index step {name} did not complete"
        );
    }
    let ordinal = approval["ordinal"]
        .as_u64()
        .context("Missing cutover ordinal")?;
    server
        .approve_step(
            ApiRequest::default()
                .with_path("run_id", id)
                .with_path("ordinal", &ordinal.to_string()),
        )
        .await?;
    wait_for_run(server, id, "done").await?;
    Ok(())
}

pub async fn enroll_lens(server: &ServerApiClient, management: &ServerApiClient) -> Result<()> {
    server.apply_provider(asset("lens")?).await?;
    let probe: Value = management
        .probe_provider(ApiRequest::default().with_path("name", PROVIDER))
        .await?
        .json()?;
    ensure!(
        probe["passed"] == true && probe["embed_dimensions"] == 768,
        "Lens probe failed"
    );
    let bound: Value = management
        .put_inference(
            ApiRequest::json(&json!({
                "expected_revision": 0, "provider_config": PROVIDER,
                "embedding": {"model": "gte-modernbert-base-int8"},
                "rerank": {"model": "gte-reranker-modernbert-base-int8", "max_candidates": 8},
                "shadow": {"semantic_index": false, "rerank": false}, "timeout_ms": 60000,
            }))?
            .with_path("id", COLLECTION),
        )
        .await?
        .json()?;
    let job: Value = server
        .enqueue_job(ApiRequest::json(&json!({
            "kind": "semantic", "collection_id": field(&bound, "collection_id")?,
        }))?)
        .await?
        .json()?;
    let id = field(&job, "job_id")?;
    timeout(Duration::from_secs(300), async {
        loop {
            let result: Value = server
                .get_job(ApiRequest::default().with_path("job_id", id))
                .await?
                .json()?;
            let state = field(&result, "state")?;
            if state == "succeeded" {
                return Ok(());
            }
            ensure!(
                !matches!(state, "failed" | "cancelled" | "superseded"),
                "Semantic build ended: {state}"
            );
            sleep(Duration::from_secs(1)).await;
        }
    })
    .await
    .context("Semantic index build timed out")??;
    let binding: Value = management
        .get_inference(ApiRequest::default().with_path("id", COLLECTION))
        .await?
        .json()?;
    let revision = binding["revision"]
        .as_u64()
        .context("Missing binding revision")?;
    management
        .enroll_inference(
            ApiRequest::json(&json!({"expected_revision": revision}))?.with_path("id", COLLECTION),
        )
        .await?;
    Ok(())
}

#[derive(Deserialize)]
pub struct Hit {
    source_id: String,
    source_path: String,
    source_content_hash: String,
    metadata: HitMetadata,
    pub text: String,
}

#[derive(Deserialize)]
struct HitMetadata {
    location: HitLocation,
}

#[derive(Deserialize)]
struct HitLocation {
    character_start: usize,
}

pub async fn search(
    server: &ServerApiClient,
    query: &str,
    semantic: bool,
) -> Result<BTreeMap<String, Vec<Hit>>> {
    let result: Value = server
        .hybrid_search(ApiRequest::json(&json!({
            "query": query,
            "top_k": 20,
            "filter": {"collections": [COLLECTION]},
            "disclose_execution": true,
        }))?)
        .await?
        .json()?;
    if semantic {
        let stages = result["execution"]["stages"]
            .as_array()
            .context("Missing execution stages")?;
        for name in ["embedding", "reranking"] {
            ensure!(
                stages
                    .iter()
                    .any(|stage| stage["stage"] == name && stage["applied"] == true),
                "Search did not apply Lens stage {name}"
            );
        }
    } else {
        ensure!(
            result["envelope"]["provider_fingerprint"] == "local/local-hash@1/256",
            "Search did not use the local hash embedder"
        );
    }
    let hits: Vec<Hit> = serde_json::from_value(result["hits"].clone())?;
    let mut by_path: BTreeMap<String, Vec<Hit>> = BTreeMap::new();
    for hit in hits {
        by_path
            .entry(hit.source_path.clone())
            .or_default()
            .push(hit);
    }
    for matches in by_path.values_mut() {
        matches.sort_by_key(|hit| hit.metadata.location.character_start);
    }
    Ok(by_path)
}

#[derive(Debug, PartialEq, Eq)]
pub struct SourceVersion {
    id: String,
    pub digest: String,
}

pub async fn resolve_source(
    server: &ServerApiClient,
    path: &str,
    hits: &[Hit],
) -> Result<SourceVersion> {
    let first = hits
        .first()
        .with_context(|| format!("Search did not cite {path}"))?;
    let source: Value = server
        .get_source(ApiRequest::default().with_path("source_id", &first.source_id))
        .await?
        .json()?;
    let digest = field(&source, "content_hash")?;
    ensure!(
        source["source_id"] == first.source_id
            && source["filename"] == path
            && hits
                .iter()
                .all(|hit| hit.source_id == first.source_id && hit.source_content_hash == digest),
        "Search citation does not match the current source {path}"
    );
    Ok(SourceVersion {
        id: first.source_id.clone(),
        digest: digest.to_owned(),
    })
}

#[derive(Deserialize)]
struct EvidencePage {
    evidence_id: String,
    from: usize,
    rows: Vec<Value>,
    total: Option<usize>,
    has_more: bool,
}

pub async fn read_evidence(
    server: &ServerApiClient,
    pointer: &EvidencePointer,
    columns: &[&str],
) -> Result<Vec<Value>> {
    let request = ApiRequest::default().with_path("evidence_id", &pointer.evidence_id);
    let manifest: Value = server.get_manifest(request.clone()).await?.json()?;
    ensure!(
        manifest["evidence_id"] == pointer.evidence_id
            && manifest["tenant"] == "slices"
            && manifest["logical_result_hash"] == pointer.logical_result_hash,
        "Manifest hash differs from document for {}",
        pointer.evidence_id
    );
    let declared = manifest["schema"]["columns"]
        .as_array()
        .context("Missing evidence schema")?;
    ensure!(
        declared
            .iter()
            .map(|column| column["name"].as_str())
            .eq(columns.iter().copied().map(Some)),
        "Unexpected evidence columns for {}",
        pointer.evidence_id
    );
    let completeness = &manifest["completeness"];
    ensure!(
        completeness["truncated"] == false
            && completeness["rows_excluded"].as_u64().unwrap_or(0) == 0,
        "Incomplete evidence manifest for {}",
        pointer.evidence_id
    );
    let total = completeness["rows_covered"]
        .as_u64()
        .context("Missing covered row count")?;
    let total = usize::try_from(total)?;
    let mut rows = Vec::new();
    loop {
        let mut page_request = request.clone();
        page_request.query = vec![
            ("from".into(), rows.len().to_string()),
            ("limit".into(), "1".into()),
        ];
        let page: EvidencePage = server.get_rows(page_request).await?.json()?;
        ensure!(
            page.evidence_id == pointer.evidence_id
                && page.from == rows.len()
                && page.total == Some(total)
                && page.rows.len() == (total - rows.len()).min(1),
            "Incomplete evidence page for {}",
            pointer.evidence_id
        );
        ensure!(
            page.rows.iter().all(|row| row
                .as_object()
                .is_some_and(|row| row.len() == columns.len()
                    && columns.iter().all(|column| row.contains_key(*column)))),
            "Unexpected row columns for {}",
            pointer.evidence_id
        );
        rows.extend(page.rows);
        ensure!(
            page.has_more == (rows.len() < total),
            "Invalid evidence pagination"
        );
        if !page.has_more {
            return Ok(rows);
        }
    }
}
