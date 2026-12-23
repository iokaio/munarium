// SPDX-License-Identifier: Apache-2.0
//! Apply the fictional declaration, queue a slice and inspect publication state.
//! Configure its source and reviewed contracts before running this example.

use munarium_matrix_client::MatrixClient;
use munarium_matrix_types::{Asset, QueryDocumentDoc};

fn declaration() -> Result<QueryDocumentDoc, Box<dyn std::error::Error>> {
    let yaml = include_str!("../../../fixtures/query-documents/document.yaml");
    match munarium_matrix_types::parse_asset(yaml)? {
        Asset::QueryDocument(mut document) => {
            document.metadata.name = "fictional-pipeline-rust".into();
            Ok(*document)
        }
        _ => Err("fixture is not a query document".into()),
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let url = std::env::var("MUNARIUM_MATRIX_URL")
        .unwrap_or_else(|_| "https://localhost:8180".to_string());
    let token = std::env::var("MUNARIUM_MATRIX_TOKEN").ok();
    let client = match std::env::var_os("MUNARIUM_MATRIX_CA_BUNDLE_FILE") {
        Some(path) => MatrixClient::with_ca_bundle_file(&url, token.as_deref(), path)?,
        None => MatrixClient::new(&url, token.as_deref()),
    };
    let document = declaration()?;
    client.apply_query_document(&document).await?;
    let job = client
        .run_query_document(&document.metadata.name, "2026-09-30")
        .await?;
    println!("queued: {:?}", job.jobs);
    let slices = client
        .query_document_slices(&document.metadata.name)
        .await?;
    for slice in slices.slices {
        println!(
            "{}: {} (published: {})",
            slice.slice, slice.state, slice.published
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn declaration_contains_both_ordered_sections() {
        let document = super::declaration().unwrap();
        let names: Vec<_> = document
            .spec
            .sections
            .iter()
            .map(|s| s.name.as_str())
            .collect();
        assert_eq!(names, ["joined", "events"]);
        assert_eq!(document.spec.slices.dates.len(), 2);
    }
}
