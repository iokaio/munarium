// SPDX-License-Identifier: Apache-2.0
//! The asset fixture trees are the validator's real test suite.
//!
//! `fixtures/assets/valid/` must validate clean. `fixtures/assets/invalid/`
//! holds one file per fail-closed rule, and **the file name is the finding
//! code it must produce** — so a case that stops firing is a rename away from
//! obvious, not a silent green.
//!
//! The last test closes the loop in the other direction: it scans the
//! validator's own source for every code it can emit and fails if one has no
//! fixture. Adding a rule without a case is therefore a build failure, and the
//! exemption list makes the few unreachable-from-YAML codes explicit rather
//! than merely absent.

use std::path::{Path, PathBuf};

use munarium_matrix_types::{parse_asset, validate::is_error};

fn fixtures(sub: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/assets")
        .join(sub)
}

fn yaml_files(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("read {}: {e}", dir.display()))
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "yaml"))
        .collect();
    v.sort();
    assert!(!v.is_empty(), "no fixtures in {}", dir.display());
    v
}

#[test]
fn every_valid_fixture_parses_and_validates_clean() {
    for path in yaml_files(&fixtures("valid")) {
        let text = std::fs::read_to_string(&path).unwrap();
        let asset =
            parse_asset(&text).unwrap_or_else(|e| panic!("{}: did not parse: {e}", path.display()));
        let errors: Vec<_> = asset.validate().into_iter().filter(is_error).collect();
        assert!(
            errors.is_empty(),
            "{} should be valid, got {errors:#?}",
            path.display()
        );
    }
}

#[test]
fn query_document_requires_safe_pinned_and_explicit_declarations() {
    let fixture = include_str!("../../../fixtures/assets/valid/query-document.yaml");
    for yaml in [
        fixture.replace("reports/pipeline", "evidence/pipeline"),
        fixture.replace("open-opportunities@1", "open-opportunities"),
        fixture.replace("open-opportunities@1", "open-opportunities@0"),
        fixture.replace("sourceClass: sales", "sourceClass: '..'"),
        fixture.replace("slice: true", "slice: false"),
        fixture.replace("\"2026-10-31\"", "\"2026-09-30\""),
        fixture.replace("name: accounts", "name: opportunities"),
        fixture.replace("accessLevel: 2", "accessLevel: -1"),
    ] {
        let asset = parse_asset(&yaml).unwrap();
        assert!(asset.validate().iter().any(is_error), "accepted {yaml}");
    }
    for yaml in [
        fixture.replace("accessLevel: 2, ", ""),
        fixture.replace("compartments: [sales]", "compartment: [sales]"),
        fixture.replace("slice: true", "slice: true, extra: 1"),
    ] {
        assert!(parse_asset(&yaml).is_err(), "accepted {yaml}");
    }
}

#[test]
fn dynamodb_kind_round_trips_without_the_adapter_crate() {
    use munarium_matrix_types::{assets::AdapterKind, Asset};

    let yaml = include_str!("../../../fixtures/assets/valid/dynamodb-datasource.yaml");
    let Asset::DataSource(source) = parse_asset(yaml).unwrap() else {
        panic!("expected a DynamoDB DataSource");
    };
    assert_eq!(source.spec.adapter, AdapterKind::Dynamodb);
    assert_eq!(source.spec.adapter.as_str(), "dynamodb");
    assert_eq!(
        serde_json::to_value(source.spec.adapter).unwrap(),
        "dynamodb"
    );
}

#[test]
fn dynamodb_secret_heuristic_exempts_only_a_region_shaped_value() {
    let fixture = include_str!("../../../fixtures/assets/valid/dynamodb-datasource.yaml");
    // The table lives in sync.entity, outside the connection secret heuristic.
    let long_table = "dapi-fictional-inventory-with-a-long-valid-table-name";
    let yaml = fixture
        .replace("table: Inventory", &format!("table: {long_table}"))
        .replace("region: us-east-1", "region: sk-east-1");
    assert!(parse_asset(&yaml).unwrap().validate().is_empty());
    for rejected in [
        yaml.replace("region: sk-east-1", "region: sk-example-invalid"),
        yaml.replace("  connection:", "  connection:\n    other: sk-east-1"),
        yaml.replace("  adapter: dynamodb", "  adapter: postgres"),
        yaml.replace("    consistentRead: true", "    other: sk-east-1"),
    ] {
        assert!(parse_asset(&rejected)
            .unwrap()
            .validate()
            .iter()
            .any(|finding| { finding.code == "credential.literal" }));
    }
}

#[test]
fn dynamodb_validation_refuses_deletes_and_source_snapshot_markers() {
    let fixture = include_str!("../../../fixtures/assets/valid/dynamodb-datasource.yaml");
    for yaml in [
        fixture.replace("{ kind: unsupported }", "{ kind: hard }"),
        fixture.replace("{ kind: unsupported }", "{ kind: soft, column: item }"),
        fixture.replace(
            "  sync:",
            "  snapshot: { kind: dynamodb_scan, replayLevel: sealed_result }\n  sync:",
        ),
        fixture.replace(
            "  sync:",
            "  snapshot: { kind: native, replayLevel: source_time_travel }\n  sync:",
        ),
        fixture.replace("    projection: [item]", "    projection: []"),
        fixture.replace("    region: us-east-1\n", ""),
        fixture.replace("    mode: snapshot", "    mode: manifest"),
    ] {
        assert!(
            parse_asset(&yaml)
                .unwrap()
                .validate()
                .iter()
                .any(|finding| { finding.code == "datasource.dynamodb-scan" }),
            "{yaml}"
        );
    }
}

#[test]
fn dynamodb_validation_names_unsupported_partitions() {
    use munarium_matrix_types::validate::is_dynamodb_region;
    for region in ["us-west-2", "us-gov-west-1", "cn-north-1"] {
        assert!(is_dynamodb_region(region), "{region}");
    }
    for region in [
        "eusc-de-east-1",
        "us-iso-east-1",
        "us-isob-east-1",
        "eu-isoe-west-1",
    ] {
        let fixture = include_str!("../../../fixtures/assets/valid/dynamodb-datasource.yaml");
        let raw = fixture.replace("us-east-1", region);
        let findings = parse_asset(&raw).unwrap().validate();
        assert!(
            findings
                .iter()
                .any(|finding| finding.code == "datasource.dynamodb-scan"
                    && finding.message.contains(region)),
            "{region}: {findings:?}"
        );
    }
}

#[test]
fn every_invalid_fixture_produces_the_code_its_filename_names() {
    for path in yaml_files(&fixtures("invalid")) {
        let expected = path.file_stem().unwrap().to_string_lossy().to_string();
        let text = std::fs::read_to_string(&path).unwrap();

        // Every invalid fixture must reach the VALIDATOR. If serde rejects it
        // first the fixture is testing serde, not the rule its name claims —
        // and the rule would then be untested while the test stayed green.
        let asset = parse_asset(&text).unwrap_or_else(|e| {
            panic!(
                "{} must parse and then fail validation, but serde rejected it                  first: {e}. Fix the fixture so it exercises '{expected}'.",
                path.display()
            )
        });

        let findings = asset.validate();
        let codes: Vec<&str> = findings.iter().map(|f| f.code.as_str()).collect();
        assert!(
            codes.contains(&expected.as_str()),
            "{} must produce '{expected}', produced {codes:?}",
            path.display()
        );
        assert!(
            findings.iter().any(is_error),
            "{} produced '{expected}' but only as an advisory",
            path.display()
        );
    }
}

/// Codes that get no invalid fixture, each with the reason. Anything not
/// listed here needs one.
const NO_FIXTURE: &[(&str, &str)] = &[
    (
        "envelope.kind",
        "parse_asset dispatches ON kind, so a mismatched kind never reaches a typed validator",
    ),
    (
        "authorization.classes-ignored",
        "advisory: source_native uses the first class and ignores additional classes",
    ),
    (
        "mapping.authority-inert",
        "advisory: `authority` under shadow mode is inert, not invalid",
    ),
    (
        "limits.above-inline-seal",
        "advisory: the deployment determines which larger results can be sealed",
    ),
];

fn codes_emitted_by_the_validator() -> Vec<String> {
    // Scan the validator's own text. `Finding::new(` is followed by the code as
    // the first argument, on the same line or the next one after rustfmt.
    const SRC: &str = include_str!("../src/validate.rs");
    let mut out = Vec::new();
    let mut rest = SRC;
    while let Some(i) = rest.find("Finding::new(") {
        rest = &rest[i + "Finding::new(".len()..];
        let Some(open) = rest.find('"') else { break };
        // Only accept a literal that starts within the argument list, not one
        // several lines away (which would mean the code was a variable).
        if rest[..open].contains(';') {
            continue;
        }
        let after = &rest[open + 1..];
        let Some(close) = after.find('"') else { break };
        let code = &after[..close];
        if code.contains('.') && !code.contains(' ') {
            out.push(code.to_string());
        }
        rest = after;
    }
    out.sort();
    out.dedup();
    out
}

#[test]
fn every_rule_the_validator_can_emit_has_a_fixture_or_a_stated_reason() {
    let have: Vec<String> = yaml_files(&fixtures("invalid"))
        .iter()
        .map(|p| p.file_stem().unwrap().to_string_lossy().to_string())
        .collect();
    let exempt: Vec<&str> = NO_FIXTURE.iter().map(|(c, _)| *c).collect();

    let emitted = codes_emitted_by_the_validator();
    assert!(
        emitted.len() > 20,
        "the source scan found only {} codes — it has stopped working, \
         which would make this test vacuously green",
        emitted.len()
    );

    let missing: Vec<&String> = emitted
        .iter()
        .filter(|c| !have.contains(c) && !exempt.contains(&c.as_str()))
        .collect();
    assert!(
        missing.is_empty(),
        "these validator rules have no invalid fixture: {missing:#?}\n\
         add fixtures/assets/invalid/<code>.yaml, or list the code in \
         NOT_REACHABLE_FROM_YAML with a reason"
    );

    // And the reverse: a fixture naming a code no rule emits is a stale test.
    let stale: Vec<&String> = have.iter().filter(|c| !emitted.contains(c)).collect();
    assert!(
        stale.is_empty(),
        "these fixtures name codes the validator no longer emits: {stale:#?}"
    );
}

#[test]
fn inline_seal_advisory_names_both_limits() {
    let text = std::fs::read_to_string(fixtures("valid/contract.open-pipeline.yaml")).unwrap();
    let findings = parse_asset(&text.replace("maxBytes: 1048576", "maxBytes: 8388609"))
        .unwrap()
        .validate();
    let note = findings
        .iter()
        .find(|v| v.code == "limits.above-inline-seal")
        .unwrap();
    assert!(!is_error(note));
    for term in [
        "1 MiB",
        "8 MiB",
        "Matrix",
        "Server",
        "MUNARIUM_MATRIX_SERVER_INLINE_SEAL_BYTES",
    ] {
        assert!(note.message.contains(term), "{}", note.message);
    }
}
