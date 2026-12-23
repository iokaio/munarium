// SPDX-License-Identifier: Apache-2.0
mod evidence;
mod matrix;
mod server;

use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    path::Path,
    process::Command,
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use munarium_client::{
    MunariumClientOptions, MunariumError,
    server_api::{ApiRequest, ServerApiClient},
};
use munarium_matrix_client::{ClientError, MatrixClient};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::time::{sleep, timeout};

use evidence::{EvidencePointer, evidence_pointers};
use matrix::capture_slice;
use server::{Hit, SourceVersion, build_hash, enroll_lens, read_evidence, resolve_source, search};

const DATES: [&str; 2] = ["2026-09-30", "2026-10-31"];
const FOLDER: &str = "workshop-policies";
const HISTORY_REQUIRED: &str = "query_document_history_required";
const SLICE_CHANGED: &str = "query_document_slice_changed";
const HASH_QUERY: &str =
    "Juniper Workshop production work orders station stock ceramic dispatch handling policies";

async fn apply_assets(matrix: &MatrixClient, names: &[&str]) -> Result<()> {
    for name in names {
        let yaml = fs::read_to_string(format!("/fixtures/assets/{name}.yaml"))?;
        matrix
            .apply(&yaml)
            .await
            .with_context(|| format!("Apply {name}"))?;
    }
    Ok(())
}

fn stage(source: &str, revision: &str) -> Result<()> {
    let status = Command::new("python3")
        .args(["/fixture.py", source, revision])
        .status()
        .context("Start the fixture loader")?;
    ensure!(
        status.success(),
        "Fixture loader failed for {source} {revision}"
    );
    Ok(())
}

struct FolderItem {
    asset: String,
    path: String,
}

async fn folder_item(management: &MatrixClient, name: &str, phase: &str) -> Result<FolderItem> {
    let bytes = fs::read(format!("/fixtures/folder/{phase}/{name}"))?;
    let expected = format!("sha256:{:x}", Sha256::digest(bytes));
    timeout(Duration::from_secs(180), async {
        loop {
            match management.document_status(FOLDER, name).await {
                Ok(item) => {
                    ensure!(
                        item.asset_ref == format!("{FOLDER}@1")
                            && item.item_id == name
                            && item.server_path.starts_with("workshop/policies/")
                            && item.server_path.ends_with(&format!("/{name}")),
                        "Unexpected folder binding for {name}"
                    );
                    if item
                        .provenance
                        .as_ref()
                        .is_some_and(|value| value["sourceVersion"] == expected)
                    {
                        return Ok(FolderItem {
                            asset: item.asset_ref,
                            path: item.server_path,
                        });
                    }
                }
                Err(ClientError::Problem(problem)) if problem.status == 404 => {}
                Err(error) => return Err(error.into()),
            }
            sleep(Duration::from_secs(1)).await;
        }
    })
    .await
    .with_context(|| format!("Timed out waiting for folder item {name}"))?
}

async fn synchronize_policies(
    matrix: &MatrixClient,
    management: &MatrixClient,
    server: &ServerApiClient,
    server_management: &ServerApiClient,
) -> Result<BTreeMap<&'static str, String>> {
    apply_assets(matrix, &["folder-source"]).await?;
    ensure!(
        matrix.sync_documents(FOLDER).await?.accepted == 1,
        "Folder scan was not queued"
    );
    let original = folder_item(management, "handling.md", "initial").await?;
    let retired = folder_item(management, "retired.md", "initial").await?;
    for name in ["handling.md", "dispatch.md"] {
        let target = Path::new("/policies").join(name);
        let pending = target.with_extension("tmp");
        fs::write(&pending, policy_bytes(name)?)?;
        fs::rename(&pending, &target)?;
    }
    fs::remove_file("/policies/retired.md")?;
    ensure!(
        matrix.sync_documents(FOLDER).await?.accepted == 1,
        "Folder scan was not queued"
    );
    let updated = BTreeMap::from([
        (
            "dispatch.md",
            folder_item(management, "dispatch.md", "updated")
                .await?
                .path,
        ),
        (
            "handling.md",
            folder_item(management, "handling.md", "updated")
                .await?
                .path,
        ),
    ]);
    ensure!(
        updated["handling.md"] == original.path,
        "Updated policy changed source path"
    );
    let denial = timeout(Duration::from_secs(180), async {
        loop {
            if let Some(event) = management
                .document_denials(None, 100)
                .await?
                .events
                .into_iter()
                .find(|event| {
                    event.asset_ref == retired.asset
                        && event.item_id == "retired.md"
                        && event.reason == "deleted"
                        && event.server_path.as_ref() == Some(&retired.path)
                })
            {
                return Ok::<_, ClientError>(event.id);
            }
            sleep(Duration::from_secs(1)).await;
        }
    })
    .await
    .context("Timed out waiting for deletion from the completed folder scan")??;
    let retention: Value = server_management
        .change_source_retention(ApiRequest::json(
            &json!({"path": retired.path, "action": "deny"}),
        )?)
        .await?
        .json()?;
    ensure!(
        retention["path"] == retired.path && retention["denied"] == true,
        "Server did not confirm the exact retired-path denial"
    );
    let retired_source_id = retention["source_id"]
        .as_str()
        .context("Missing retired source ID")?;
    match server
        .get_source(ApiRequest::default().with_path("source_id", retired_source_id))
        .await
    {
        Err(MunariumError::Unexpected {
            status: Some(410), ..
        }) => {}
        Err(error) => return Err(error.into()),
        Ok(_) => bail!("Server still serves the retired policy"),
    }
    let acknowledgement = management.acknowledge_document_denial(&denial).await?;
    ensure!(
        acknowledgement["acknowledged"] == true,
        "Matrix did not acknowledge the denial"
    );
    Ok(updated)
}

fn policy_bytes(name: &str) -> Result<String> {
    Ok(fs::read_to_string(Path::new("/fixtures/folder/updated").join(name))?.replace("\r\n", "\n"))
}

struct Slice {
    name: &'static str,
    date: &'static str,
    path: String,
}

async fn publish(matrix: &MatrixClient, name: &'static str, date: &'static str) -> Result<Slice> {
    let path = capture_slice(matrix, name, date, None, None)
        .await?
        .context("Capture did not publish")?;
    let expected = format!("workshop/slices/{name}/{date}.md");
    ensure!(path == expected, "Expected publication of {expected}");
    Ok(Slice { name, date, path })
}

async fn capture_documents(matrix: &MatrixClient) -> Result<Vec<Slice>> {
    apply_assets(
        matrix,
        &[
            "postgres-source",
            "workshop-joined",
            "workshop-orders",
            "production-slices",
        ],
    )
    .await?;
    let production_early = publish(matrix, "production-slices", DATES[0]).await?;
    stage("postgres", "second")?;
    let production_late = publish(matrix, "production-slices", DATES[1]).await?;
    stage("dynamo", "initial")?;
    apply_assets(matrix, &["dynamo-source", "workshop-stock", "stock-slices"]).await?;
    let stock_early = publish(matrix, "stock-slices", DATES[0]).await?;
    stage("dynamo", "second")?;
    let stock_late = publish(matrix, "stock-slices", DATES[1]).await?;
    for (contract, document) in [
        ("workshop-no-history", "no-history"),
        ("workshop-unbounded", "unbounded-join"),
    ] {
        apply_assets(matrix, &[contract, document]).await?;
        capture_slice(matrix, document, DATES[0], Some(HISTORY_REQUIRED), None).await?;
    }
    Ok(vec![
        production_early,
        production_late,
        stock_early,
        stock_late,
    ])
}

async fn verify_changed_slice(matrix: &MatrixClient, original: &Slice) -> Result<()> {
    stage("postgres", "changed")?;
    capture_slice(
        matrix,
        "production-slices",
        DATES[0],
        Some(SLICE_CHANGED),
        Some(&original.path),
    )
    .await?;
    ensure!(
        matrix
            .query_document_slices("production-slices")
            .await?
            .slices
            .iter()
            .any(|status| status.slice == DATES[0]
                && status.published
                && status.path.as_deref() == Some(original.path.as_str())),
        "Changed slice refusal did not preserve the original publication"
    );
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
struct Resolved {
    citations: BTreeSet<(String, String)>,
    lines: Vec<String>,
    documents: BTreeMap<String, DocumentProof>,
}

#[derive(Debug, PartialEq, Eq)]
struct DocumentProof {
    version: SourceVersion,
    pointers: BTreeMap<String, EvidencePointer>,
}

const PRODUCTION_SECTIONS: &[(&str, &[&str])] = &[
    ("stations", &["order_id", "station_name", "units"]),
    ("orders", &["order_id", "units"]),
];
const STOCK_SECTIONS: &[(&str, &[&str])] = &[("stock", &["id", "revision", "units"])];

fn row_signature(row: &Value, fields: &[&str]) -> Result<String> {
    fields
        .iter()
        .map(|name| match &row[name] {
            Value::String(text) => Ok(text.clone()),
            Value::Number(number) => Ok(number.to_string()),
            _ => bail!("Evidence row is missing its {name} value"),
        })
        .collect::<Result<Vec<_>>>()
        .map(|values| values.join(":"))
}

async fn resolve_slices(
    server: &ServerApiClient,
    documents: &[Slice],
    hits: &BTreeMap<String, Vec<Hit>>,
    original: Option<&Resolved>,
) -> Result<Resolved> {
    let mut citations = BTreeSet::new();
    let mut lines = Vec::new();
    let mut verified = BTreeMap::new();
    for slice in documents {
        let matches = hits.get(&slice.path).with_context(|| {
            format!(
                "Search did not cite {}; returned {:?}",
                slice.path,
                hits.keys()
            )
        })?;
        let version = resolve_source(server, &slice.path, matches).await?;
        let pointers = if let Some(original) = original {
            // Lens may cite just one excerpt. The matching source hash ties that
            // excerpt to the same document and verified evidence pointers.
            let proof = &original.documents[&slice.path];
            ensure!(
                version == proof.version,
                "Lens cited a different document version for {}",
                slice.path
            );
            proof.pointers.clone()
        } else {
            let text = matches
                .iter()
                .map(|hit| hit.text.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            ensure!(
                text.contains(&format!("Slice: {}", slice.date)),
                "Wrong slice date in {}",
                slice.path
            );
            evidence_pointers(&text)?
        };
        let sections = match slice.name {
            "production-slices" => PRODUCTION_SECTIONS,
            "stock-slices" => STOCK_SECTIONS,
            _ => bail!("Unexpected document type {}", slice.name),
        };
        ensure!(
            pointers.len() == sections.len(),
            "Unexpected section count for {}",
            slice.path
        );
        let mut values = BTreeMap::new();
        for &(section, columns) in sections {
            let pointer = pointers
                .get(section)
                .with_context(|| format!("Missing {section} in {}", slice.path))?;
            let rows = read_evidence(server, pointer, columns).await?;
            let fields = if section == "stock" {
                &columns[1..]
            } else {
                columns
            };
            values.insert(
                section,
                rows.iter()
                    .map(|row| row_signature(row, fields))
                    .collect::<Result<Vec<_>>>()?
                    .join(","),
            );
            ensure!(
                citations.insert((
                    pointer.evidence_id.to_owned(),
                    pointer.logical_result_hash.to_owned()
                )),
                "A sealed citation was reused across sections or slices"
            );
        }
        let date = slice.date;
        lines.push(match slice.name {
            "production-slices" => format!(
                "postgres {date} stations={} orders={}",
                values["stations"], values["orders"]
            ),
            _ => format!("dynamodb {date} stock={}", values["stock"]),
        });
        verified.insert(slice.path.clone(), DocumentProof { version, pointers });
    }
    Ok(Resolved {
        citations,
        lines,
        documents: verified,
    })
}

async fn semantic_hits(
    server: &ServerApiClient,
    documents: &[Slice],
    policies: &BTreeMap<&str, String>,
) -> Result<BTreeMap<String, Vec<Hit>>> {
    let mut queries = BTreeMap::new();
    for slice in documents {
        let topic = match slice.name {
            "production-slices" => "kiln press production work orders",
            "stock-slices" => "ceramic stock arrivals inventory",
            _ => bail!("Unknown slice document {}", slice.name),
        };
        queries.insert(
            &slice.path,
            format!("Recorded {topic} as of {}", slice.date),
        );
    }
    queries.insert(
        &policies["handling.md"],
        "Where should broken pottery be isolated?".into(),
    );
    queries.insert(
        &policies["dispatch.md"],
        "What do workers do before a shipment is collected?".into(),
    );
    let mut selected = BTreeMap::new();
    for (path, query) in queries {
        let mut hits = search(server, &query, true).await?;
        let matches = hits
            .remove(path)
            .with_context(|| format!("Lens did not cite {path}"))?;
        selected.insert(path.clone(), matches);
    }
    Ok(selected)
}

fn server_client(role: &str) -> Result<ServerApiClient> {
    Ok(ServerApiClient::rest(
        MunariumClientOptions::new("https://server:8080")
            .token(env::var(role)?)
            .uid("slice-demo")
            .request_timeout(Duration::from_secs(180))
            .with_ca_bundle_file("/trust/ca.crt"),
    )?)
}

#[tokio::main]
async fn main() -> Result<()> {
    let server = server_client("DEMO_SERVER_RW")?;
    let management = server_client("DEMO_SERVER_MGMT")?;
    let matrix = MatrixClient::with_ca_bundle_file(
        "https://dynamodb:8180",
        Some(&env::var("DEMO_MATRIX_RW")?),
        "/trust/ca.crt",
    )?;
    let matrix_management = MatrixClient::with_ca_bundle_file(
        "https://dynamodb:8180",
        Some(&env::var("DEMO_MATRIX_MGMT")?),
        "/trust/ca.crt",
    )?;
    timeout(Duration::from_secs(180), async {
        loop {
            match matrix.healthz().await {
                Ok(true) => {}
                Ok(false) | Err(ClientError::Transport(_)) => {
                    sleep(Duration::from_secs(1)).await;
                    continue;
                }
                Err(error) => return Err(error.into()),
            }
            match matrix.version().await {
                Ok(version) if version.server_compatibility.as_deref() == Some("exact") => {
                    ensure!(
                        version.version == "1.6.0"
                            && version.server_version.as_deref() == Some("1.6.0"),
                        "Expected Matrix and Server 1.6.0"
                    );
                    return Ok(());
                }
                Ok(_) | Err(ClientError::Transport(_)) => {}
                Err(error) => return Err(error.into()),
            }
            sleep(Duration::from_secs(1)).await;
        }
    })
    .await
    .context("Matrix did not report exact Server compatibility")??;

    eprintln!("Synchronizing the fictional policy folder");
    let policies = synchronize_policies(&matrix, &matrix_management, &server, &management).await?;
    eprintln!("Capturing PostgreSQL and DynamoDB slices");
    let documents = capture_documents(&matrix).await?;

    eprintln!("Building and checking the hash index");
    build_hash(&server).await?;
    let hits = search(&server, HASH_QUERY, false).await?;
    let resolved = resolve_slices(&server, &documents, &hits, None).await?;
    ensure!(
        resolved.citations.len() == 6,
        "Hash evidence coverage mismatch"
    );

    eprintln!("Checking that a changed capture preserves the first publication");
    verify_changed_slice(&matrix, &documents[0]).await?;
    eprintln!("Building and checking the Lens index");
    enroll_lens(&server, &management).await?;
    let hits = semantic_hits(&server, &documents, &policies).await?;
    let semantic = resolve_slices(&server, &documents, &hits, Some(&resolved)).await?;
    ensure!(semantic == resolved, "Lens changed the resolved evidence");
    for (name, phrase) in [
        ("handling.md", "violet bin"),
        ("dispatch.md", "amber dispatch board"),
    ] {
        let path = &policies[name];
        let matches = hits
            .get(path)
            .with_context(|| format!("Lens did not find {path}"))?;
        let version = resolve_source(&server, path, matches).await?;
        ensure!(
            matches.iter().any(|hit| hit.text.contains(phrase)),
            "Missing cited policy text for {name}"
        );
        let expected = format!("{:x}", Sha256::digest(policy_bytes(name)?));
        ensure!(
            version.digest == expected,
            "Server did not index the updated bytes of {name}"
        );
    }

    println!(
        "folder initial=handling.md,retired.md updated=dispatch.md,handling.md deleted=retired.md"
    );
    for line in resolved.lines {
        println!("{line}");
    }
    println!("refused no-history={HISTORY_REQUIRED}");
    println!("refused unbounded-join={HISTORY_REQUIRED}");
    println!("refused changed-slice={SLICE_CHANGED}");
    println!(
        "hash slice-documents={} sealed-sections={}",
        documents.len(),
        resolved.citations.len()
    );
    println!(
        "lens policy-documents={} slice-documents={} sealed-sections={}",
        policies.len(),
        documents.len(),
        semantic.citations.len()
    );
    Ok(())
}
