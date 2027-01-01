// SPDX-License-Identifier: Apache-2.0
//! Drive the real CLI against a collecting session created on another machine.
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;

fn resume(changed: bool, paged: bool) {
    let root = tempfile::tempdir().unwrap();
    for name in ["b.txt", "a.txt", "c.txt"] {
        std::fs::write(root.path().join(name), name).unwrap();
    }
    let dates = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(dates.path(), r#"{"c.txt":"2026-03-04"}"#).unwrap();
    let socket = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", socket.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let mut requests = Vec::new();
        let mut sealed = false;
        for conn in socket.incoming() {
            let mut req = BufReader::new(conn.unwrap());
            let mut line = String::new();
            req.read_line(&mut line).unwrap();
            let path = line
                .split_whitespace()
                .nth(1)
                .unwrap()
                .strip_prefix("/v1/ingest/bulk/blkp-demo")
                .unwrap()
                .to_owned();
            let mut len = 0;
            loop {
                line.clear();
                assert!(req.read_line(&mut line).unwrap() > 0);
                if line == "\r\n" {
                    break;
                }
                if let Some(n) = line.to_lowercase().strip_prefix("content-length: ") {
                    len = n.trim().parse().unwrap();
                }
            }
            let mut data = vec![0; len];
            req.read_exact(&mut data).unwrap();
            let body: Value = serde_json::from_slice(&data).unwrap_or_default();
            let mut code = 200;
            let response=match path.as_str() {
                "" if sealed => json!({"status":"open","pending":2,"failed":0}),
                "" if paged => json!({"status":"collecting","total":3,"received":2,"next_part":3,"part_sizes":[1],"next_parts_after":1}),
                "?parts_after=1" if paged => json!({"status":"collecting","total":3,"received":2,"next_part":3,"part_sizes":[1]}),
                "" | "?include_needed=true"=>json!({"status":"collecting","total":3,"received":2,"next_part":3,"part_sizes":[1,1]}),
                "/parts" if changed && body["part"]==2=>{code=400;json!({"detail":"manifest part 2 differs"})}
                "/parts"=>json!({"status":"collecting","received":body["part"]}),
                "/seal"=>{sealed=true;json!({"status":"open"})},
                "/needed"=>json!({"needed":["a.txt"],"next_after":"a.txt"}),
                "/needed?after=a.txt"=>json!({"needed":["c.txt"]}),
                "/chunk"=>json!({"results":[{"document_date_removed":body["files"][0]["document_date"].is_null()}]}),
                "/complete"=>json!({"status":"completed"}),
                _=>{code=400;json!({"detail":"unexpected route"})}
            }.to_string();
            write!(req.get_mut(),"HTTP/1.1 {code} result\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",response.len()).unwrap();
            let end = path == "/complete" || code != 200 || path == "?include_needed=true";
            requests.push((path, body));
            if end {
                break;
            }
        }
        requests
    });
    let result = std::process::Command::new(env!("CARGO_BIN_EXE_mmctl"))
        .env("MUNARIUMCTL_URL", url)
        .env_remove("MUNARIUMCTL_TOKEN")
        .env_remove("MUNARIUMCTL_CA_BUNDLE_FILE")
        .args(["bulk", "upload", "--dir"])
        .arg(root.path())
        .args(["--resume", "blkp-demo", "--chunk-files", "1"])
        .arg("--document-dates")
        .arg(dates.path())
        .output()
        .unwrap();
    let log = String::from_utf8_lossy(&result.stderr);
    assert_eq!(result.status.success(), !changed, "{log}");
    let mut calls = server.join().unwrap();
    if paged {
        assert_eq!(calls.remove(2).0, "?parts_after=1");
    }
    assert_eq!(calls[0].0, "");
    for i in 1..=if changed { 2 } else { 3 } {
        assert_eq!(calls[i].0, "/parts");
        assert_eq!(calls[i].1["part"], i);
        assert_eq!(calls[i].1["files"].as_array().unwrap().len(), 1);
        assert_eq!(
            calls[i].1["files"][0]["filename"],
            ["a.txt", "b.txt", "c.txt"][i - 1]
        );
        // Only the file named in the dates file states one.
        assert_eq!(
            calls[i].1["files"][0]["document_date"],
            [Value::Null, Value::Null, json!("2026-03-04")][i - 1]
        );
    }
    if changed {
        assert_eq!(calls.len(), 3);
        assert!(
            log.contains("part 2") && log.contains("new session"),
            "{log}"
        );
    } else {
        assert_eq!(calls[4].0, "/seal");
        let names: Vec<_> = calls
            .iter()
            .filter(|(p, _)| p == "/chunk")
            .map(|(_, b)| {
                let file = &b["files"][0];
                (file["filename"].clone(), file["document_date"].clone())
            })
            .collect();
        assert_eq!(
            names,
            [
                (json!("a.txt"), Value::Null),
                (json!("c.txt"), json!("2026-03-04"))
            ]
        );
        assert_eq!(
            log.matches("1 files had a document date and were sent without one")
                .count(),
            1,
            "{log}"
        );
        assert_eq!(calls.last().unwrap().0, "/complete");
    }
}

#[test]
fn resume_rebuilds_received_parts_before_sending_new_ones() {
    resume(false, false)
}

#[test]
fn changed_part_stops_before_any_new_entries() {
    resume(true, false)
}

#[test]
fn resume_reads_each_receipt_page_before_new_entries() {
    resume(false, true)
}
