// SPDX-License-Identifier: Apache-2.0
use munarium_client::{
    server_api::{ApiRequest, ServerApiClient},
    MunariumClientOptions, Result,
};
use serde_json::{json, Value};

async fn scenario(api: ServerApiClient) -> Result<()> {
    let version: Value = api.version_info(ApiRequest::default()).await?.json()?;
    assert_eq!(version["version"], munarium_client::TARGET_SERVER_VERSION);
    let shape = "apiVersion: munarium.ioka.io/v1\nkind: Shape\nmetadata: {name: api-rust-docs, version: 1}\nspec:\n  fact:\n    schema: {type: object}\n";
    api.apply_shape(ApiRequest {
        body: shape.as_bytes().to_vec(),
        content_type: "text/yaml".into(),
        ..Default::default()
    })
    .await?;
    let name = format!(
        "api-rust-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let collection: Value = api
        .create_collection(ApiRequest::json(
            &json!({"name":name,"shape_ref":"api-rust-docs@1","access_level":0,"compartments":[]}),
        )?)
        .await?
        .json()?;
    let id = collection["id"].as_str().unwrap();
    let first: Value = api
        .get_collection_vocabulary(ApiRequest::default().with_path("id", id))
        .await?
        .json()?;
    let input = ApiRequest::json(&json!({"revision":first["revision"],"enabled":true,"auto_generate":false,"sampling":null,"groups":[["purchase order","procurement request"]]}))?.with_path("id", id);
    let saved: Value = api
        .replace_collection_vocabulary(input.clone())
        .await?
        .json()?;
    assert!(saved["sampling"].is_null());
    assert!(matches!(
        api.replace_collection_vocabulary(input).await,
        Err(munarium_client::MunariumError::InvalidInput { .. })
    ));
    let disabled: Value = api
        .update_collection_vocabulary(
            ApiRequest::json(&json!({"revision":saved["revision"],"enabled":false}))?
                .with_path("id", id),
        )
        .await?
        .json()?;
    assert_eq!(disabled["enabled"], false);
    let revision: Value = api
        .get_vocabulary_revision(ApiRequest::default().with_path("id", id))
        .await?
        .json()?;
    assert_eq!(revision["revision"], disabled["revision"]);
    assert!(matches!(
        api.get_source(ApiRequest::default().with_path("source_id", "src-absent"))
            .await,
        Err(munarium_client::MunariumError::NotFound { .. })
    ));
    Ok(())
}

pub async fn run(endpoint: &str, token: &str, grpc: bool) -> usize {
    let options = MunariumClientOptions::new(endpoint)
        .token(token)
        .uid("api-rust-conformance");
    let client = if grpc {
        ServerApiClient::grpc(options).await
    } else {
        ServerApiClient::rest(options)
    };
    let result = match client {
        Ok(client) => scenario(client).await,
        Err(error) => Err(error),
    };
    match result {
        Ok(()) => {
            println!("PASS complete API vocabulary and source references (grpc={grpc})");
            0
        }
        Err(error) => {
            eprintln!("FAIL complete API: {error}");
            1
        }
    }
}

async fn open(
    options: impl Into<munarium_client::ClientConnectionOptions>,
    grpc: bool,
) -> Result<ServerApiClient> {
    if grpc {
        ServerApiClient::grpc(options).await
    } else {
        ServerApiClient::rest(options)
    }
}

async fn open_typed(
    options: munarium_client::ClientConnectionOptions,
    grpc: bool,
) -> Result<munarium_client::MunariumClient> {
    if grpc {
        munarium_client::MunariumClient::grpc(options).await
    } else {
        munarium_client::MunariumClient::rest(options)
    }
}

fn query(parameters: &[(&str, &str)]) -> ApiRequest {
    ApiRequest {
        query: parameters
            .iter()
            .map(|&(key, value)| (key.into(), value.into()))
            .collect(),
        ..ApiRequest::default()
    }
}

async fn operator_scenario(endpoint: &str, token: &str, grpc: bool) -> Result<()> {
    use munarium_client::MunariumError;

    let mgmt = std::env::var("MUNARIUM_MGMT_TOKEN").expect("management fixture token");
    let other = std::env::var("MUNARIUM_OTHER_MGMT_TOKEN").expect("other tenant fixture token");
    let provider = std::env::var("MUNARIUM_OPERATOR_PROVIDER").expect("operator provider fixture");
    let bundle = std::env::var_os("MUNARIUM_TEST_CA_BUNDLE_FILE");
    let options = MunariumClientOptions::new(endpoint).uid("c01-rust");
    let configure = |token: &str| {
        let options = options.clone().token(token);
        match &bundle {
            Some(path) => options.with_ca_bundle_file(path),
            None => options.into(),
        }
    };
    let admin = open(configure(&mgmt), grpc).await?;
    let writer = open(configure(token), grpc).await?;
    let foreign = open(configure(&other), grpc).await?;
    let version: Value = admin.version_info(ApiRequest::default()).await?.json()?;
    assert_eq!(version["version"], munarium_client::TARGET_SERVER_VERSION);

    let status_request = ApiRequest::default().with_path("name", &provider);
    let audit_request = query(&[("operator", "c01-operator"), ("limit", "1")]);
    let window = query(&[
        ("from", "2000-01-01T00:00:00Z"),
        ("to", "2000-01-02T00:00:00Z"),
    ]);
    let status: Value = admin
        .inference_status(status_request.clone())
        .await?
        .json()?;
    assert_eq!(status["provider_config"], provider);
    assert_eq!(status["scheme"], "https");
    assert_eq!(status["host"], "127.0.0.1");
    assert_eq!(status["readiness"]["state"], "unreachable");
    let audit: Value = admin
        .console_actions_report(audit_request.clone())
        .await?
        .json()?;
    let rows = audit["rows"].as_array().expect("console action rows");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["action"], "token.revoke");
    let mut older = audit_request.clone();
    older.query.push((
        "cursor".into(),
        audit["next_cursor"].as_str().expect("next cursor").into(),
    ));
    let second_page: Value = admin.console_actions_report(older).await?.json()?;
    let rows = second_page["rows"].as_array().expect("console action rows");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["action"], "token.issue");
    assert!(second_page["next_cursor"].is_null());
    let report: Value = admin.inference_report(window.clone()).await?.json()?;
    assert_eq!(report["from"], window.query[0].1);
    assert_eq!(report["to"], window.query[1].1);
    let endpoints = report["endpoints"].as_array().expect("inference endpoints");
    assert_eq!(endpoints.len(), 1);
    let row = &endpoints[0];
    assert_eq!(row["provider_config"], provider);
    assert_eq!(row["attempts"], 1);
    assert_eq!(row["latency_samples"], 1);
    assert_eq!(row["p50_latency_ms"], 17.0);
    assert_eq!(row["p95_latency_ms"], 17.0);

    assert!(matches!(
        admin.console_actions_report(query(&[("limit", "0")])).await,
        Err(MunariumError::InvalidInput { .. })
    ));
    assert!(matches!(
        foreign.inference_status(status_request.clone()).await,
        Err(MunariumError::NotFound { .. })
    ));
    for refused in [
        writer.inference_status(status_request).await,
        writer.console_actions_report(audit_request).await,
        writer.inference_report(window).await,
    ] {
        assert!(matches!(refused, Err(MunariumError::Forbidden { .. })));
    }

    if let Some(bundle) = bundle {
        let writer_options = options.clone().token(token).with_ca_bundle_file(&bundle);
        let typed = open_typed(writer_options, grpc).await?;
        let version = typed
            .commands
            .create_version(Default::default(), None)
            .await?;
        assert_eq!(typed.query.head(&version.version_id).await?, 0);

        let (_, authority) = endpoint.split_once("://").expect("TLS fixture URL");
        for endpoint in [format!("HTTPS://{authority}"), authority.to_owned()] {
            let variant = MunariumClientOptions::new(endpoint)
                .with_ca_bundle_file(&bundle)
                .token(token)
                .uid("c01-rust");
            let typed = open_typed(variant.clone(), grpc).await?;
            assert_eq!(typed.query.head(&version.version_id).await?, 0);
            let api = open(variant, grpc).await?;
            let info: Value = api.version_info(ApiRequest::default()).await?.json()?;
            assert_eq!(info["version"], munarium_client::TARGET_SERVER_VERSION);
        }

        let host = std::env::var("MUNARIUM_TEST_WRONG_TLS_HOST").expect("wrong-name TLS fixture");
        let (_, port) = endpoint
            .rsplit_once(':')
            .expect("test endpoint has an explicit port");
        let wrong = MunariumClientOptions::new(format!("https://{host}:{port}"))
            .with_ca_bundle_file(bundle)
            .token(token)
            .uid("c01-rust")
            .read_retries(0);
        let untrusted = options.token(token).read_retries(0).into();
        for (label, bad) in [("missing CA", untrusted), ("wrong name", wrong)] {
            let result = match open(bad.clone(), grpc).await {
                Ok(client) => client.version_info(ApiRequest::default()).await,
                Err(error) => Err(error),
            };
            assert!(
                matches!(result, Err(MunariumError::Transport { .. })),
                "{label}: {result:?}"
            );
            let result = match open_typed(bad, grpc).await {
                Ok(client) => client.query.head(&version.version_id).await,
                Err(error) => Err(error),
            };
            assert!(
                matches!(result, Err(MunariumError::Transport { .. })),
                "{label}: {result:?}"
            );
        }
    }
    Ok(())
}

pub async fn run_operator(endpoint: &str, token: &str, grpc: bool) -> usize {
    match operator_scenario(endpoint, token, grpc).await {
        Ok(()) => {
            println!("PASS operator routes and transport trust (grpc={grpc})");
            0
        }
        Err(error) => {
            eprintln!("FAIL operator conformance (grpc={grpc}): {error}");
            1
        }
    }
}
