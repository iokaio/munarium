// SPDX-License-Identifier: Apache-2.0
use super::*;

#[tokio::test]
async fn endpoint_scheme_controls_tls_and_ca_validation() {
    let path = std::env::temp_dir().join(format!("c01-{}.pem", uuid::Uuid::new_v4()));
    for endpoint in ["HTTPS://fixture.test:50051", "fixture.test:50051"] {
        let options = MunariumClientOptions::new(endpoint)
            .with_ca_bundle_file(&path)
            .token("fixture")
            .uid("fixture")
            .connect_timeout(Duration::from_secs(1))
            .request_timeout(Duration::from_secs(1))
            .read_retries(0);
        let normalized = options.clone().normalize().unwrap();
        assert!(normalized.options.endpoint.starts_with("https://"));
        assert!(matches!(
            MunariumClient::rest(options.clone()),
            Err(MunariumError::InvalidInput { .. })
        ));
        assert!(matches!(
            MunariumClient::grpc(options).await,
            Err(MunariumError::InvalidInput { .. })
        ));
    }
    for endpoint in ["http://fixture.test:50051", "HTTP://fixture.test:50051"] {
        let options = MunariumClientOptions::new(endpoint).with_ca_bundle_file(&path);
        let normalized = options.clone().normalize().unwrap();
        assert_eq!(
            normalized.grpc_endpoint().unwrap().uri().scheme_str(),
            Some("http")
        );
        assert!(MunariumClient::rest(options).is_ok());
    }
}

#[tokio::test]
async fn empty_and_malformed_bundles_fail_on_both_transports() {
    let path = std::env::temp_dir().join(format!("c01-{}.pem", uuid::Uuid::new_v4()));
    for pem in [
        "",
        "not a certificate",
        "-----BEGIN CERTIFICATE-----\nYWJj\n-----END CERTIFICATE-----\n",
    ] {
        std::fs::write(&path, pem).unwrap();
        let options =
            MunariumClientOptions::new("https://fixture.test:50051").with_ca_bundle_file(&path);
        let rest = server_api::ServerApiClient::rest(options.clone());
        let grpc = server_api::ServerApiClient::grpc(options).await;
        std::fs::remove_file(&path).unwrap();
        assert!(matches!(rest, Err(MunariumError::InvalidInput { .. })));
        assert!(matches!(grpc, Err(MunariumError::InvalidInput { .. })));
    }
}
