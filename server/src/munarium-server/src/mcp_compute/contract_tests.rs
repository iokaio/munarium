// SPDX-License-Identifier: Apache-2.0
use super::*;
use munarium_core::evidence::MEDIA_TYPE_PARQUET;

fn manifest() -> EvidenceManifest {
    serde_json::from_value(json!({
        "contract_version":munarium_core::evidence::CONTRACT_VERSION.trim(),
        "canon":"canon@1", "tenant":"test", "kind":"table",
        "logical_result_hash":sha(b"logical"),"artifact_hash":sha(b"csv"),
        "bytes_len":3,"media_type":MEDIA_TYPE_CSV,
        "source":{"source_id":"fiction","source_version":1,"adapter":"postgres"},
        "versions":{"policy":"policy@1"},
        "schema":{"columns":[{"id":"a","name":"qty","type":"decimal","nullable":true,
                              "unit":"USD","scale":2,"additivity":"sum"}]},
        "identity":{"row_id_rule":"keys"},
        "completeness":{"truncated":false},
        "snapshot_vector":[], "execution":{"started_at":"a","ended_at":"b"},
        "authorization_class":{"access_level":0,"compartments":[]}
    }))
    .unwrap()
}

#[test]
fn strict_fields_and_utf8_byte_limits() {
    let hash = sha(b"csv");
    let program = "é".repeat(4096);
    let mut a =
        json!({"mode":"run","evidence_id":"é".repeat(128),"program":program,"artifact_hash":hash});
    assert_eq!(parse(&a).unwrap().program.unwrap().source, program);
    for (k, v) in [
        ("mode", json!("other")),
        ("mode", json!(1)),
        ("program", json!("")),
        ("program", json!(format!("{program}x"))),
        ("program", Value::Null),
        ("evidence_id", json!("é".repeat(129))),
        ("evidence_id", json!("")),
        ("artifact_hash", json!(hash.to_uppercase())),
        ("artifact_hash", json!("sha256:")),
        ("operation_key", Value::Null),
        ("route", json!("other")),
    ] {
        let mut bad = a.clone();
        bad[k] = v;
        assert!(parse(&bad).is_err(), "{k}");
    }
    let mut long = a.clone();
    long["program"] = json!(format!("{program}x"));
    let refused = parse(&long).err().unwrap();
    let detail = refused["detail"].as_str().unwrap();
    assert!(detail.contains("code_mode.program_bytes"), "{detail}");
    for k in ["mode", "evidence_id", "program", "artifact_hash"] {
        let mut bad = a.clone();
        bad.as_object_mut().unwrap().remove(k);
        assert!(parse(&bad).is_err());
    }
    a["mode"] = json!("describe");
    assert!(parse(&a).is_err());
    a.as_object_mut().unwrap().remove("program");
    assert!(parse(&a).is_err());
    a.as_object_mut().unwrap().remove("artifact_hash");
    assert!(parse(&a).is_ok());
}

#[test]
fn declarations_keep_each_name_and_comment_on_one_line() {
    let mut m = manifest();
    for s in [
        "*/\n}; type Extra = {",
        "a\"\\\r\n/*",
        "\u{2028}////\u{2029}",
        "\0\u{202e}=",
        "😀",
        "__proto__",
        "constructor",
        "",
    ] {
        let c = &mut m.schema.columns[0];
        c.name = s.into();
        c.unit = Some(s.into());
        c.additivity = Some(s.into());
        let d = declarations(&m, 0, 100_000).unwrap().0;
        let line = d.lines().nth(1).unwrap();
        assert_eq!(d.lines().nth(2), Some("};"));
        assert!(line.is_ascii());
        assert_eq!(line.matches("/*").count(), 1);
        assert_eq!(line.matches("*/").count(), 1);
        let (name, comment) = line
            .trim()
            .strip_prefix("readonly ")
            .unwrap()
            .split_once(": string | null; /* ")
            .unwrap();
        assert_eq!(serde_json::from_str::<String>(name).unwrap(), s);
        assert!(
            comment.ends_with(" */") && comment.contains("decimal") && comment.contains("scale=2")
        );
        assert!(comment.contains("unit=") && comment.contains("additivity="));
    }
}

#[test]
fn describe_reports_gaps_and_reuses_run_eligibility() {
    let mut m = manifest();
    assert_eq!(
        coverage(&m),
        json!({"truncated":false,"rows_excluded":null,"denied_columns":null,"masked":null})
    );
    assert!(describe("ev", &m, None, 100_000, false).unwrap()["rows"].is_null());
    m.redaction =
        Some(serde_json::from_value(json!({"denied_columns":["internal"],"masked":true})).unwrap());
    m.completeness.rows_excluded = Some(3);
    assert_eq!(
        coverage(&m),
        json!({"truncated":false,"rows_excluded":3,"denied_columns":["internal"],"masked":true})
    );
    m.bytes_len = 33_554_432;
    m.identity.rows = Some(100_000);
    assert!(eligible(&m, false).is_ok());
    assert!(declarations(&m, 0, 100_000)
        .unwrap()
        .0
        .contains("work budget"));
    for case in 0..9 {
        let mut n = m.clone();
        match case {
            0 => n.bytes_len += 1,
            1 => n.identity.rows = Some(100_001),
            2 => n.identity.rows = Some(-1),
            3 => n.kind = EvidenceKind::Count,
            4 => n.kind = EvidenceKind::Observations,
            5 => n.media_type = MEDIA_TYPE_PARQUET.into(),
            6 => n.completeness.truncated = true,
            7 => n.schema.columns.push(n.schema.columns[0].clone()),
            _ => n.schema.columns[0].name = "x".repeat(1_048_576),
        }
        let why = eligible(&n, false).unwrap_err();
        assert!(why["type"].as_str().unwrap().ends_with(if case == 6 {
            "evidence-incomplete"
        } else {
            "evidence-not-computable"
        }));
        let d = describe("ev", &n, None, 100_000, false).unwrap();
        assert_eq!(d["computable"], false);
        assert_eq!(d["reason"], why["reason"]);
    }
}

#[test]
fn the_table_decides_between_the_standard_and_the_large_limits() {
    let mut m = manifest();
    m.schema.columns.truncate(1);
    let mut second = m.schema.columns[0].clone();
    second.name.push('2');
    m.schema.columns.push(second);
    const MIB: i64 = 1 << 20;
    // Without a row count, two columns need at least two bytes for a record.
    for (bytes, rows, off, on) in [
        (32 * MIB, Some(100_000), Some("standard"), Some("standard")),
        (32 * MIB + 1, Some(100_000), None, Some("large")),
        (32 * MIB, Some(100_001), None, Some("large")),
        (256 * MIB, Some(1_000_000), None, Some("large")),
        (256 * MIB + 1, Some(1_000_000), None, None),
        (256 * MIB, Some(1_000_001), None, None),
        (200_001, None, Some("standard"), Some("standard")),
        (200_002, None, Some("standard"), Some("large")),
        (32 * MIB, None, Some("standard"), Some("large")),
        (256 * MIB, None, None, Some("large")),
    ] {
        m.bytes_len = bytes;
        m.identity.rows = rows;
        assert_eq!(eligible(&m, false).ok(), off, "{bytes} {rows:?}");
        assert_eq!(eligible(&m, true).ok(), on, "{bytes} {rows:?}");
        let described = describe("ev", &m, None, 100_000, true).unwrap();
        assert_eq!(described["computable"], on.is_some());
        // The limits are those of the profile that this table gets.
        let limits = if on == Some("standard") {
            (100_000, 32 * MIB)
        } else {
            (1_000_000, 256 * MIB)
        };
        assert_eq!(described["limits"]["rows"], limits.0, "{bytes} {rows:?}");
        assert_eq!(described["limits"]["table_bytes"], limits.1);
    }
    let why = eligible(&m, false).unwrap_err();
    assert!(why["detail"]
        .as_str()
        .unwrap()
        .contains("the standard profile limits"));
    m.bytes_len += 1;
    let why = eligible(&m, true).unwrap_err();
    assert!(why["detail"]
        .as_str()
        .unwrap()
        .contains("the large profile limits"));
    // Another reason names the profile of the table, not the largest one.
    (m.bytes_len, m.identity.rows) = (100, Some(4));
    m.schema.columns[1].name = m.schema.columns[0].name.clone();
    let why = eligible(&m, true).unwrap_err();
    assert_eq!(why["reason"], "duplicate_columns");
    assert!(why["detail"]
        .as_str()
        .unwrap()
        .contains("the standard profile limits"));
}

#[test]
fn every_column_fits_whole_or_is_refused_including_escaped_comments() {
    let mut m = manifest();
    let column = &mut m.schema.columns[0];
    column.name = "a\u{2028}*/\n\"😀".into();
    column.unit = Some("kg*/\r\n\"".into());
    let (full, _) = declarations(&m, 0, 100_000).unwrap();
    let line = full.split_inclusive('\n').nth(1).unwrap();
    // Count the exact extra bytes in both representations, including escaping.
    let size = |s: &str| {
        crate::mcp_tools::structured_result("projection", json!({"declarations":s}))
            .to_string()
            .len()
    };
    let bytes = size(line) - size("");
    assert_eq!(encoded_bytes(line), bytes);
    assert_eq!(declarations(&m, 0, bytes).unwrap(), (full, None));
    let too_long = declarations(&m, 0, bytes - 1).unwrap_err();
    assert_eq!(too_long["reason"], "column_name_too_long");
    let mut second = m.schema.columns[0].clone();
    second.name = "b\u{2028}*/\n\"😀".into();
    m.schema.columns.push(second);
    let (first, next) = declarations(&m, 0, bytes).unwrap();
    assert_eq!(next, Some(1));
    assert_eq!(first.lines().nth(2), Some("};"));
    let (last, next) = declarations(&m, 1, bytes).unwrap();
    assert_eq!(next, None);
    assert!(last.lines().nth(1).unwrap().starts_with("  readonly \"b"));
}

#[test]
fn paging_reserves_space_for_the_coverage_and_large_request_ids() {
    let mut m = manifest();
    let budget = column_budget(&m, 106496, &json!(1), false).unwrap();
    let large = column_budget(&m, 106496, &json!("x".repeat(4096)), false).unwrap();
    assert!(large < budget);
    m.redaction = Some(
        serde_json::from_value(json!({"denied_columns":["\"".repeat(8000)],"masked":true}))
            .unwrap(),
    );
    let redacted = column_budget(&m, 106496, &json!(1), false).unwrap();
    assert!(redacted < budget - 47000);
    assert!(column_budget(&m, 8192, &json!(1), false).is_err());
}

#[test]
fn compute_input_forms_guide_callers_on_every_field_combination() {
    let empty = json!({"mode":"run","evidence_id":"ev","artifact_hash":sha(b"csv"),"program":""});
    let p = parse(&empty).err().unwrap();
    assert!(p["type"].as_str().unwrap().ends_with("program-invalid"));
    for mode in ["describe", "run"] {
        for mask in 0..8 {
            let mut a = json!({"mode":mode,"evidence_id":"ev"});
            for (i, (key, value)) in [
                ("artifact_hash", json!(sha(b"csv"))),
                ("program", json!("rows => rows.length")),
                ("column_offset", json!(0)),
            ]
            .into_iter()
            .enumerate()
            {
                if mask & (1 << i) != 0 {
                    a[key] = value;
                }
            }
            if matches!((mode, mask), ("describe", 0 | 5) | ("run", 3)) {
                assert!(parse(&a).is_ok());
            } else {
                let p = parse(&a).err().expect("incompatible fields");
                assert!(p["type"].as_str().unwrap().ends_with("invalid-input"));
                let detail = p["detail"].as_str().unwrap();
                if mode == "run" && mask & 1 == 0 {
                    assert!(detail.contains("from describe"));
                }
                if mode == "describe" && mask & 2 != 0 {
                    assert!(detail.contains("Only run accepts program"));
                }
                assert!(detail.contains("artifact_hash"), "{mode} {mask}: {detail}");
                assert!(
                    detail.contains(if mode == "run" {
                        "program"
                    } else {
                        "column_offset"
                    }),
                    "{mode} {mask}: {detail}"
                );
            }
        }
    }
}
