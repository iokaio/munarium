// SPDX-License-Identifier: Apache-2.0
//! Exercise the emulator opt-in through the production adapter build.

use munarium_matrix_adapter_dynamodb::{DynamoAdapter, DynamoConfig};
use munarium_matrix_types::{parse_asset, Asset};

#[test]
fn emulator_endpoint_requires_explicit_opt_in() {
    let Asset::DataSource(source) = parse_asset(include_str!(
        "../../../fixtures/dynamodb-query-document/source.yaml"
    ))
    .unwrap() else {
        panic!("expected a DataSource");
    };
    let config = DynamoConfig::from_data_source(&source).unwrap();
    // This integration-test executable contains one test. Its environment is
    // isolated from the parent and from the adapter's other test binaries.
    std::env::remove_var("MUNARIUM_MATRIX_DYNAMODB_LOCAL");
    let refusal = match DynamoAdapter::new(config.clone()) {
        Ok(_) => panic!("the default must refuse the emulator"),
        Err(refusal) => refusal,
    };
    assert_eq!(refusal.code, "policy_denied");
    std::env::set_var("MUNARIUM_MATRIX_DYNAMODB_LOCAL", "1");
    assert!(DynamoAdapter::new(config).is_ok());
    std::env::remove_var("MUNARIUM_MATRIX_DYNAMODB_LOCAL");
}
