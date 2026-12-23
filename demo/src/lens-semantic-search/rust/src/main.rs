// SPDX-License-Identifier: Apache-2.0
use anyhow::{Result, bail, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use munarium_client::MunariumClientOptions;
use munarium_client::server_api::{ApiRequest, ServerApiClient};
use scoring::{Evidence, Hit, Ranked, TOP_K, rows, table};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, env, fs, io, time::Duration};
use tokio::time::sleep;

mod scoring;

const EMBED: &str = "gte-modernbert-base-int8";
const RERANK: &str = "gte-reranker-modernbert-base-int8";
const PROVIDER: &str = "support-lens";
const TICK: Duration = Duration::from_secs(1);

fn client(token_variable: &str) -> Result<ServerApiClient> {
    Ok(ServerApiClient::rest(
        MunariumClientOptions::new(env::var("MUNARIUM_REST_URL")?)
            .token(env::var(token_variable)?)
            .uid("lens-demo")
            .with_ca_bundle_file("/trust/ca.crt"),
    )?)
}

fn yaml(file: &str) -> Result<ApiRequest> {
    Ok(ApiRequest {
        body: fs::read(format!("/fixtures/{file}"))?,
        content_type: "text/yaml".into(),
        ..ApiRequest::default()
    })
}

fn text<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    value[key]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("Missing string {key} in Server response"))
}

async fn wait_for_server(api: &ServerApiClient) -> Result<()> {
    for _ in 0..90 {
        if api.readyz(ApiRequest::default()).await.is_ok() {
            let version: Value = api.version_info(ApiRequest::default()).await?.json()?;
            ensure!(version["version"] == "1.6.0", "Expected Server 1.6.0");
            return Ok(());
        }
        sleep(TICK).await;
    }
    bail!("Server readiness timed out")
}

async fn build(api: &ServerApiClient, collection: &str, kind: &str) -> Result<Value> {
    let job: Value = api
        .enqueue_job(ApiRequest::json(
            &json!({"kind": kind, "collection_id": collection}),
        )?)
        .await?
        .json()?;
    let id = text(&job, "job_id")?;
    for _ in 0..180 {
        let status: Value = api
            .get_job(ApiRequest::default().with_path("job_id", id))
            .await?
            .json()?;
        match text(&status, "state")? {
            "succeeded" => return Ok(status["result"].clone()),
            "pending" | "running" => sleep(TICK).await,
            _ => bail!("{kind} build failed: {status}"),
        }
    }
    bail!("Timed out waiting for {kind} job {id}")
}

struct Demo {
    api: ServerApiClient,
    control: ServerApiClient,
    collection: String,
    questions: Vec<[String; 2]>,
}

impl Demo {
    async fn bind(&self, revision: u64, rerank: bool, shadow: bool) -> Result<u64> {
        let mut settings = json!({
            "expected_revision": revision,
            "provider_config": PROVIDER,
            "embedding": {"model": EMBED},
            "shadow": {"semantic_index": shadow, "rerank": shadow},
            "timeout_ms": 30000,
        });
        if rerank {
            settings["rerank"] = json!({"model": RERANK, "max_candidates": TOP_K});
        }
        let response: Value = self
            .control
            .put_inference(ApiRequest::json(&settings)?.with_path("id", &self.collection))
            .await?
            .json()?;
        Ok(serde_json::from_value(response["revision"].clone())?)
    }

    async fn search(&self, question: &str, index: &str, stages: &[&str]) -> Result<Vec<Hit>> {
        let response: Value = self
            .api
            .hybrid_search(ApiRequest::json(&json!({
                "query": question,
                "filter": {"collections": [&self.collection]},
                "top_k": TOP_K,
                "disclose_execution": true,
            }))?)
            .await?
            .json()?;
        let envelope = &response["envelope"];
        ensure!(
            envelope["index_version"] == index,
            "Unexpected serving index"
        );
        let receipts = response["execution"]["stages"].as_array();
        let mut seen = BTreeSet::new();
        for receipt in receipts.into_iter().flatten() {
            let stage = text(receipt, "stage")?;
            seen.insert(stage);
            ensure!(
                receipt["applied"] == true && receipt["state"] == "ready",
                "Stage failed: {receipt}"
            );
            if stage == "reranking" {
                ensure!(
                    receipt["scored"].as_u64().unwrap_or_default() > 0,
                    "Reranker scored no candidates"
                );
            }
        }
        ensure!(
            seen == stages.iter().copied().collect(),
            "Unexpected inference stages: {seen:?}"
        );
        if !stages.is_empty() {
            ensure!(
                text(envelope, "provider_fingerprint")?.ends_with("/768"),
                "Expected 768 dimensions"
            );
        }
        let hits: Vec<Hit> = serde_json::from_value(response["hits"].clone())?;
        ensure!(hits.len() == TOP_K, "Incomplete retrieval head");
        Ok(hits)
    }

    async fn evaluate(&self, index: &str, stages: &[&str]) -> Result<Ranked> {
        let mut results = Ranked::new();
        for [case, question] in &self.questions {
            results.insert(case.clone(), self.search(question, index, stages).await?);
        }
        Ok(results)
    }

    async fn shadow(&self, hash: &str, baseline: &Ranked) -> Result<()> {
        for (position, [case, question]) in self.questions.iter().take(2).enumerate() {
            ensure!(
                self.search(question, hash, &[]).await? == baseline[case],
                "Shadow changed serving results"
            );
            let mut ready = false;
            for _ in 0..60 {
                let state: Value = self
                    .control
                    .get_inference(ApiRequest::default().with_path("id", &self.collection))
                    .await?
                    .json()?;
                let attempts: usize = state["usage"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|usage| usage["purpose"] == "shadow")
                    .filter_map(|usage| usage["attempts"].as_u64())
                    .map(|attempts| attempts as usize)
                    .sum();
                if attempts >= (position + 1) * 2 {
                    ready = true;
                    break;
                }
                sleep(TICK).await;
            }
            ensure!(ready, "Shadow attempts missing for {case}");
        }
        Ok(())
    }

    async fn transition(
        &self,
        enroll: bool,
        revision: u64,
        hash: &str,
        semantic: &str,
    ) -> Result<u64> {
        let request = ApiRequest::json(&json!({"expected_revision": revision}))?
            .with_path("id", &self.collection);
        let (response, expected_state, expected_index) = if enroll {
            (
                self.control.enroll_inference(request).await?,
                "enrolled",
                semantic,
            )
        } else {
            (
                self.control.rollback_inference(request).await?,
                "rolled_back",
                hash,
            )
        };
        let state: Value = response.json()?;
        ensure!(
            state["state"] == expected_state
                && state["active_index_id"] == expected_index
                && state["prior_index_id"] == hash,
            "Inference transition selected the wrong index"
        );
        Ok(serde_json::from_value(state["revision"].clone())?)
    }

    async fn evaluate_enrolled(
        &self,
        revision: u64,
        hash: &str,
        semantic: &str,
        stages: &[&str],
    ) -> Result<(u64, Ranked)> {
        let enrolled = self.transition(true, revision, hash, semantic).await?;
        let results = self.evaluate(semantic, stages).await;
        let restored = self.transition(false, enrolled, hash, semantic).await?;
        Ok((restored, results?))
    }
}

async fn run() -> Result<()> {
    let api = client("MUNARIUM_TOKEN")?;
    let control = client("MUNARIUM_MGMT_TOKEN")?;
    wait_for_server(&api).await?;
    let name = format!(
        "support-{}",
        &uuid::Uuid::new_v4().simple().to_string()[..12]
    );
    eprintln!("Collection {name}");
    api.apply_shape(yaml("shape.yaml")?).await?;
    let created: Value = api
        .create_collection(ApiRequest::json(
            &json!({"name": name, "shape_ref": "support-documents@1"}),
        )?)
        .await?
        .json()?;
    let collection = text(&created, "id")?.to_owned();
    let documents = rows::<2>("/fixtures/corpus.tsv")?;
    let questions = rows::<2>("/fixtures/questions.tsv")?;
    ensure!(
        documents.len() == 14 && questions.len() == 12,
        "Unexpected default fixture size"
    );
    let mut sources = Vec::new();
    for [filename, passage] in &documents {
        let content = passage.as_bytes();
        let hash = format!("{:x}", Sha256::digest(content));
        let uploaded: Value = api
            .ingest_file(ApiRequest::json(&json!({
                "filename": format!("lens-support/{filename}"),
                "media_type": "text/plain",
                "content_base64": STANDARD.encode(content),
                "sha256": hash,
                "collections": [name],
            }))?)
            .await?
            .json()?;
        ensure!(
            uploaded["error"].is_null()
                && uploaded["sha256"] == hash
                && uploaded["bound_to"] == json!([name]),
            "Ingest did not verify: {filename}"
        );
        sources.push(text(&uploaded, "source_id")?.to_owned());
    }

    eprintln!("Building hash index");
    let hash = build(&api, &collection, "direct").await?;
    ensure!(hash["committed"] == true, "Hash build did not commit");
    let hash_index = text(&hash, "index_version_id")?;
    for source in &sources {
        let stored: Value = api
            .get_source(ApiRequest::default().with_path("source_id", source))
            .await?
            .json()?;
        ensure!(
            stored["extraction_status"] == "ok",
            "Source extraction failed"
        );
    }
    let verified: Value = api
        .verify_artifacts(ApiRequest::default().with_path("index_version_id", hash_index))
        .await?
        .json()?;
    ensure!(
        verified["results"].as_array().is_some_and(|items| {
            !items.is_empty() && items.iter().all(|item| item["verified"] == true)
        }),
        "Hash artifact verification failed"
    );
    let activated: Value = api
        .activate_collection_index(
            ApiRequest::json(&json!({
                "index_version_id": hash_index,
                "expected_active": hash["expected_active"],
            }))?
            .with_path("collection_id", &collection),
        )
        .await?
        .json()?;
    ensure!(
        activated["active"] == hash_index,
        "Hash index is not active"
    );

    let demo = Demo {
        api,
        control,
        collection,
        questions,
    };
    let baseline = demo.evaluate(hash_index, &[]).await?;
    demo.api.apply_provider(yaml("provider.yaml")?).await?;
    let request = ApiRequest::default().with_path("name", PROVIDER);
    let mut probe = Value::Null;
    for _ in 0..12 {
        probe = demo.control.probe_provider(request.clone()).await?.json()?;
        if probe["passed"] == true {
            break;
        }
        sleep(Duration::from_secs(5)).await;
    }
    ensure!(
        probe["passed"] == true && probe["embed_dimensions"] == 768,
        "Lens probe failed: {probe}"
    );
    eprintln!("Lens probe passed at 768 dimensions; building semantic index");
    demo.bind(0, true, true).await?;
    let semantic = build(&demo.api, &demo.collection, "semantic").await?;
    ensure!(
        semantic["complete"] == true
            && semantic["chunks"] == documents.len()
            && semantic["vectors"] == documents.len(),
        "Semantic build did not cover every passage"
    );
    let semantic_index = text(&semantic, "index_version_id")?;
    ensure!(
        semantic_index != hash_index,
        "Expected a separate semantic index"
    );
    demo.shadow(hash_index, &baseline).await?;

    let built: Value = demo
        .control
        .get_inference(ApiRequest::default().with_path("id", &demo.collection))
        .await?
        .json()?;
    ensure!(
        built["active_index_id"] == hash_index
            && built["semantic_index_id"] == semantic_index
            && built["semantic_chunks"] == documents.len()
            && built["semantic_vectors"] == documents.len(),
        "Semantic index changed before enrollment"
    );
    let revision = demo
        .bind(
            serde_json::from_value(built["revision"].clone())?,
            false,
            false,
        )
        .await?;
    eprintln!("Evaluating enrolled semantic index");
    let (revision, semantic_results) = demo
        .evaluate_enrolled(revision, hash_index, semantic_index, &["embedding"])
        .await?;
    let revision = demo.bind(revision, true, false).await?;
    eprintln!("Evaluating the same index with Lens reranking");
    let (_, reranked) = demo
        .evaluate_enrolled(
            revision,
            hash_index,
            semantic_index,
            &["embedding", "reranking"],
        )
        .await?;
    let restored = demo.evaluate(hash_index, &[]).await?;
    ensure!(
        restored == baseline,
        "Rollback did not restore every ordered hash result"
    );
    eprintln!("Hash index and ordered results restored");
    let evidence = Evidence::from([
        ("hash".into(), baseline),
        ("semantic".into(), semantic_results),
        ("rerank".into(), reranked),
        ("rollback".into(), restored),
    ]);
    println!("{}", serde_json::to_string(&evidence)?);
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    match env::args().skip(1).collect::<Vec<_>>().as_slice() {
        [action] if action == "score" => {
            let evidence = serde_json::from_reader(io::stdin().lock())?;
            println!("{}", table(&evidence, &rows::<3>("/oracle/answers.tsv")?)?);
            Ok(())
        }
        [action] if action == "run" => run().await,
        _ => bail!("Use run or score"),
    }
}
