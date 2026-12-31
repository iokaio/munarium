// SPDX-License-Identifier: Apache-2.0
//! Complete evidence pages and whole-table reads, on the real REST transport
//! against a scripted loopback responder. An incomplete page or a page out of
//! sequence fails the whole read, and no row reaches the caller.

use crate::{
    EvidencePlane, EvidenceRowsQuery, MunariumClient, MunariumClientOptions, MunariumError,
};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const ID: &str = "ev-table-1";
const FIELDS: [&str; 5] = ["evidence_id", "from", "rows", "total", "has_more"];

fn page(from: usize, rows: Value, total: usize, has_more: bool) -> Value {
    json!({"evidence_id": ID, "from": from, "rows": rows, "total": total, "has_more": has_more})
}

fn with(mut page: Value, field: &str, value: Value) -> Value {
    page[field] = value;
    page
}

/// Serve the replies in order, one connection each, and record the request
/// targets. A request past the script gets a 500, which no check expects.
async fn scripted(replies: Vec<(u16, Value)>) -> (MunariumClient, Arc<Mutex<Vec<String>>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let base = format!("http://{}", listener.local_addr().expect("local addr"));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    tokio::spawn(async move {
        let mut replies = replies.into_iter();
        while let Ok((mut sock, _)) = listener.accept().await {
            let mut head = Vec::new();
            while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                let mut chunk = [0u8; 1024];
                match sock.read(&mut chunk).await {
                    Ok(n) if n > 0 => head.extend_from_slice(&chunk[..n]),
                    _ => return,
                }
            }
            let head = String::from_utf8_lossy(&head).to_string();
            let target = head.split(' ').nth(1).unwrap_or_default().to_string();
            log.lock().unwrap().push(target);
            let (status, body) = replies.next().unwrap_or((500, json!({})));
            let body = body.to_string();
            let _ = sock
                .write_all(
                    format!(
                        "HTTP/1.1 {status} Scripted\r\ncontent-type: application/json\r\n\
                         content-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                )
                .await;
            let _ = sock.shutdown().await;
        }
    });
    let client = MunariumClient::rest(
        MunariumClientOptions::new(base)
            .token("devtoken")
            .uid("user-1")
            .read_retries(0),
    )
    .expect("client builds");
    (client, seen)
}

fn malformed(error: &MunariumError) -> bool {
    matches!(error, MunariumError::Unexpected { .. }) && !error.is_transient()
}

#[tokio::test]
async fn a_page_with_a_missing_null_or_wrong_field_is_refused() {
    let empty = page(0, json!([]), 0, false);
    let mut bodies = Vec::new();
    for field in FIELDS {
        let mut missing = empty.clone();
        missing.as_object_mut().unwrap().remove(field);
        bodies.push((format!("{field} missing"), missing));
        bodies.push((
            format!("{field} null"),
            with(empty.clone(), field, Value::Null),
        ));
    }
    for (field, value) in [
        ("evidence_id", json!(7)),
        ("from", json!(-1)),
        ("from", json!("0")),
        ("from", json!(0.0)),
        ("total", json!(-1)),
        ("total", json!("0")),
        ("total", json!(0.0)),
        ("has_more", json!("false")),
        ("has_more", json!(0)),
        ("rows", json!({})),
        ("rows", json!(["cell-text-1"])),
        ("rows", json!([null])),
        ("rows", json!([[]])),
    ] {
        bodies.push((
            format!("{field} = {value}"),
            with(empty.clone(), field, value),
        ));
    }
    let mut accepted = Vec::new();
    for (name, body) in bodies {
        let (client, _) = scripted(vec![(200, body)]).await;
        match client
            .evidence
            .evidence_rows(ID, EvidenceRowsQuery::default())
            .await
        {
            Ok(_) => accepted.push(name),
            Err(error) => {
                assert!(malformed(&error), "{name}: {error}");
                assert!(
                    !error.to_string().contains("cell-text-1"),
                    "{name}: {error}"
                );
            }
        }
    }
    assert!(accepted.is_empty(), "accepted: {accepted:?}");
}

/// Read and count the scripted table. Both must agree on the outcome and send
/// the same requests, whose targets are returned.
async fn read_and_count(
    replies: Vec<(u16, Value)>,
    page_size: Option<usize>,
) -> (Result<Vec<Value>, MunariumError>, Vec<String>) {
    let (client, read_seen) = scripted(replies.clone()).await;
    let rows = client.evidence.all_evidence_rows(ID, page_size).await;
    let (client, count_seen) = scripted(replies).await;
    let count = client.evidence.count_evidence_rows(ID, page_size).await;
    match (&rows, &count) {
        (Ok(rows), Ok(count)) => assert_eq!(rows.len(), *count),
        (Err(read), Err(count)) => assert_eq!(read.to_string(), count.to_string()),
        (read, count) => panic!("read and count disagree: {read:?} / {count:?}"),
    }
    let seen = read_seen.lock().unwrap().clone();
    assert_eq!(seen, *count_seen.lock().unwrap());
    (rows, seen)
}

fn target(from: usize, limit: usize) -> String {
    format!("/v1/evidence/{ID}/rows?from={from}&limit={limit}")
}

#[tokio::test]
async fn contiguous_pages_keep_order_nulls_and_empty_strings() {
    let rows = json!([
        {"region": "EMEA", "note": null},
        {"region": "AMER", "note": ""},
        {"region": "APAC", "note": "line 1\n\"quoted\""},
        {"region": null, "note": "0.00"},
        {"region": "", "note": null}
    ]);
    let (got, seen) = read_and_count(
        vec![
            (200, page(0, json!([rows[0], rows[1]]), 5, true)),
            (200, page(2, json!([rows[2], rows[3]]), 5, true)),
            (200, page(4, json!([rows[4]]), 5, false)),
        ],
        Some(2),
    )
    .await;
    assert_eq!(Value::Array(got.unwrap()), rows);
    assert_eq!(seen, [target(0, 2), target(2, 2), target(4, 2)]);
}

#[tokio::test]
async fn a_server_that_serves_fewer_rows_than_asked_still_pages() {
    let (got, seen) = read_and_count(
        vec![
            (200, page(0, json!([{"a": "1"}, {"a": "2"}]), 3, true)),
            (200, page(2, json!([{"a": "3"}]), 3, false)),
        ],
        None,
    )
    .await;
    assert_eq!(got.unwrap().len(), 3);
    assert_eq!(seen, [target(0, 1_000), target(2, 1_000)]);
}

#[tokio::test]
async fn a_verified_empty_table_reads_as_no_rows() {
    let (got, seen) = read_and_count(vec![(200, page(0, json!([]), 0, false))], None).await;
    assert_eq!(got.unwrap(), Vec::<Value>::new());
    assert_eq!(seen.len(), 1);
}

#[tokio::test]
async fn a_malformed_sequence_fails_the_whole_read() {
    let two = || json!([{"a": "cell-text-1"}, {"a": "cell-text-2"}]);
    let first = || (200, page(0, two(), 4, true));
    let mut no_final_flag = page(2, two(), 4, false);
    no_final_flag.as_object_mut().unwrap().remove("has_more");
    let mut no_total = page(2, two(), 4, false);
    no_total.as_object_mut().unwrap().remove("total");
    let cases = [
        (
            "unverified empty table",
            vec![(200, page(0, json!([]), 2, false))],
        ),
        (
            "first page not at row 0",
            vec![(200, page(1, json!([{"a": "2"}]), 2, false))],
        ),
        (
            "total shrinks",
            vec![first(), (200, page(2, json!([{"a": "3"}]), 3, false))],
        ),
        ("total grows", vec![first(), (200, page(2, two(), 6, true))]),
        (
            "final before the total",
            vec![(200, page(0, two(), 4, false))],
        ),
        ("more after the total", vec![(200, page(0, two(), 2, true))]),
        (
            "lost page",
            vec![first(), (200, page(3, json!([{"a": "4"}]), 4, false))],
        ),
        ("duplicate page", vec![first(), first()]),
        (
            "changed total on a page that fills the first total",
            vec![first(), (200, page(2, two(), 5, false))],
        ),
        (
            "repeated page that fills the total",
            vec![first(), (200, page(0, two(), 4, false))],
        ),
        (
            "shifted first page that fills the total",
            vec![(200, page(1, two(), 2, false))],
        ),
        (
            "empty page with more",
            vec![first(), (200, page(2, json!([]), 4, true))],
        ),
        ("rows past the total", vec![(200, page(0, two(), 1, false))]),
        (
            "more rows than asked",
            vec![(200, page(0, json!([{}, {}, {}]), 3, false))],
        ),
        (
            "another artifact",
            vec![
                first(),
                (
                    200,
                    with(page(2, two(), 4, false), "evidence_id", json!("ev-other")),
                ),
            ],
        ),
        ("missing has_more", vec![first(), (200, no_final_flag)]),
        ("missing total", vec![first(), (200, no_total)]),
        (
            "a row that is not an object",
            vec![first(), (200, page(2, json!([{}, 7]), 4, false))],
        ),
    ];
    for (name, replies) in cases {
        let pages = replies.len();
        let (got, seen) = read_and_count(replies, Some(2)).await;
        let error = got.expect_err(name);
        assert!(malformed(&error), "{name}: {error}");
        assert!(!error.to_string().contains("cell-text"), "{name}: {error}");
        assert_eq!(seen.len(), pages, "{name}");
    }
}

#[tokio::test]
async fn a_refusal_between_pages_reaches_the_caller() {
    let problem = json!({
        "type": "https://munarium.ioka.io/problems/evidence-forbidden",
        "title": "forbidden", "status": 403, "detail": "access withdrawn"
    });
    let (got, seen) = read_and_count(
        vec![(200, page(0, json!([{"a": "1"}]), 2, true)), (403, problem)],
        Some(1),
    )
    .await;
    let error = got.unwrap_err();
    // The registry has no typed variant for this slug, so the status carries it.
    assert!(
        matches!(&error, MunariumError::Unexpected { status: Some(403), detail, .. }
            if detail.contains("access withdrawn")),
        "{error}"
    );
    assert_eq!(seen.len(), 2);
}

#[tokio::test]
async fn a_page_size_of_zero_is_refused_before_any_request() {
    let (got, seen) = read_and_count(vec![], Some(0)).await;
    assert!(matches!(got, Err(MunariumError::InvalidInput { .. })));
    assert!(seen.is_empty());
}

/// A plane written before the helpers existed implements only the two reads.
struct TwoMethodPlane;

#[async_trait::async_trait]
impl EvidencePlane for TwoMethodPlane {
    async fn evidence(&self, _: &str) -> crate::Result<Value> {
        Ok(Value::Null)
    }

    async fn evidence_rows(
        &self,
        _: &str,
        q: EvidenceRowsQuery,
    ) -> crate::Result<crate::dto::EvidenceRowsResponse> {
        // No total: only a transport other than REST can hand this over.
        Ok(crate::dto::EvidenceRowsResponse {
            evidence_id: ID.into(),
            from: q.from.unwrap_or(0),
            rows: vec![],
            total: None,
            has_more: false,
        })
    }
}

#[tokio::test]
async fn an_existing_implementation_inherits_the_helpers_and_their_checks() {
    let error = TwoMethodPlane
        .count_evidence_rows(ID, None)
        .await
        .unwrap_err();
    assert!(malformed(&error), "{error}");
}

/// A caller's own plane. It answers from a list of pages in request order,
/// with no transport, and records each requested start.
struct ScriptedPlane {
    pages: Vec<crate::dto::EvidenceRowsResponse>,
    starts: Mutex<Vec<Option<usize>>>,
}

#[async_trait::async_trait]
impl EvidencePlane for ScriptedPlane {
    async fn evidence(&self, _: &str) -> crate::Result<Value> {
        Ok(Value::Null)
    }

    async fn evidence_rows(
        &self,
        _: &str,
        q: EvidenceRowsQuery,
    ) -> crate::Result<crate::dto::EvidenceRowsResponse> {
        let mut starts = self.starts.lock().unwrap();
        starts.push(q.from);
        Ok(self.pages[starts.len() - 1].clone())
    }
}

/// Read and count over the same pages. Both must request the same starts,
/// which are returned.
async fn read_and_count_on_plane(
    pages: &[crate::dto::EvidenceRowsResponse],
) -> (
    crate::Result<Vec<Value>>,
    crate::Result<usize>,
    Vec<Option<usize>>,
) {
    let plane = || ScriptedPlane {
        pages: pages.to_vec(),
        starts: Mutex::default(),
    };
    let (read, count) = (plane(), plane());
    let rows = read.all_evidence_rows(ID, Some(2)).await;
    let counted = count.count_evidence_rows(ID, Some(2)).await;
    let starts = read.starts.into_inner().unwrap();
    assert_eq!(starts, count.starts.into_inner().unwrap());
    (rows, counted, starts)
}

#[tokio::test]
async fn a_row_that_is_not_an_object_from_another_plane_fails_the_whole_read() {
    let starts = [Some(0), Some(2), Some(4)];
    let whole = [(0, true), (2, true), (4, false)].map(|(from, has_more)| {
        crate::dto::EvidenceRowsResponse {
            evidence_id: ID.into(),
            from,
            rows: vec![json!({"a": from}), json!({"a": from + 1})],
            total: Some(6),
            has_more,
        }
    });
    let (rows, count, seen) = read_and_count_on_plane(&whole).await;
    let expected: Vec<Value> = (0..6).map(|n| json!({"a": n})).collect();
    assert_eq!(rows.unwrap(), expected);
    assert_eq!(count.unwrap(), 6);
    assert_eq!(seen, starts);

    // The same table with one row replaced, so nothing else is wrong with it.
    for (page, row) in [(0, 0), (1, 1)] {
        let detail_wanted =
            format!("malformed evidence page sequence: rows[{row}] must be a JSON object");
        for bad in [
            json!("cell-text-1"),
            json!(7),
            Value::Null,
            json!([]),
            json!(true),
        ] {
            let case = format!("page {page} row {row} = {bad}");
            let mut pages = whole.clone();
            pages[page].rows[row] = bad;
            let (rows, count, seen) = read_and_count_on_plane(&pages).await;
            for error in [rows.expect_err(&case), count.expect_err(&case)] {
                assert!(malformed(&error), "{case}: {error}");
                assert!(
                    matches!(&error, MunariumError::Unexpected { status: None, detail, .. }
                        if *detail == detail_wanted),
                    "{case}: {error}"
                );
            }
            assert_eq!(seen, starts[..=page], "{case}");
        }
    }
}

// ---------------------------------------------------------------------------
// Raw replies cut off in transit, retries, cancellation, empty/null/array
// bodies, and gRPC refusal
// ---------------------------------------------------------------------------

fn raw_reply(status: u16, body: &str, cut: bool, sized: bool) -> Vec<u8> {
    let bytes = body.as_bytes();
    let size_header = if sized {
        format!("content-length: {}\r\n", bytes.len())
    } else {
        String::new()
    };
    let head = format!(
        "HTTP/1.1 {status} Scripted\r\ncontent-type: application/json\r\n\
         {size_header}connection: close\r\n\r\n"
    );
    let sent_len = if cut { bytes.len() / 2 } else { bytes.len() };
    let mut out = Vec::with_capacity(head.len() + sent_len);
    out.extend_from_slice(head.as_bytes());
    out.extend_from_slice(&bytes[..sent_len]);
    out
}

async fn scripted_raw(
    replies: Vec<Vec<u8>>,
    read_retries: u32,
) -> (MunariumClient, Arc<Mutex<Vec<String>>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let base = format!("http://{}", listener.local_addr().expect("local addr"));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    tokio::spawn(async move {
        let mut replies = replies.into_iter();
        while let Ok((mut sock, _)) = listener.accept().await {
            let mut head = Vec::new();
            while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                let mut chunk = [0u8; 1024];
                match sock.read(&mut chunk).await {
                    Ok(n) if n > 0 => head.extend_from_slice(&chunk[..n]),
                    _ => return,
                }
            }
            let head = String::from_utf8_lossy(&head).to_string();
            let target = head.split(' ').nth(1).unwrap_or_default().to_string();
            log.lock().unwrap().push(target);
            let reply = replies
                .next()
                .unwrap_or_else(|| raw_reply(500, "{}", false, true));
            let _ = sock.write_all(&reply).await;
            let _ = sock.shutdown().await;
        }
    });
    let client = MunariumClient::rest(
        MunariumClientOptions::new(base)
            .token("devtoken")
            .uid("user-1")
            .read_retries(read_retries),
    )
    .expect("client builds");
    (client, seen)
}

async fn read_and_count_raw(
    replies: Vec<Vec<u8>>,
    read_retries: u32,
    page_size: Option<usize>,
) -> (Result<Vec<Value>, MunariumError>, Vec<String>) {
    let (client, read_seen) = scripted_raw(replies.clone(), read_retries).await;
    let rows = client.evidence.all_evidence_rows(ID, page_size).await;
    let (client, count_seen) = scripted_raw(replies, read_retries).await;
    let count = client.evidence.count_evidence_rows(ID, page_size).await;
    match (&rows, &count) {
        (Ok(rows), Ok(count)) => assert_eq!(rows.len(), *count),
        (Err(read), Err(count)) => assert_eq!(
            std::mem::discriminant(read),
            std::mem::discriminant(count),
            "read and count disagree: {read:?} / {count:?}"
        ),
        (read, count) => panic!("read and count disagree: {read:?} / {count:?}"),
    }
    let seen = read_seen.lock().unwrap().clone();
    assert_eq!(seen, *count_seen.lock().unwrap());
    (rows, seen)
}

#[tokio::test]
async fn empty_null_and_array_success_bodies_fail_every_typed_read() {
    for body in ["", "null", "[]"] {
        let (client, seen) = scripted_raw(vec![raw_reply(200, body, false, true)], 0).await;
        let err = client
            .evidence
            .evidence_rows(ID, EvidenceRowsQuery::default())
            .await
            .expect_err(body);
        assert!(malformed(&err), "{body}: {err}");
        assert_eq!(seen.lock().unwrap().len(), 1, "{body}");

        let (got, seen) =
            read_and_count_raw(vec![raw_reply(200, body, false, true)], 0, Some(1)).await;
        let err = got.expect_err(body);
        assert!(malformed(&err), "{body}: {err}");
        assert_eq!(seen, [target(0, 1)], "{body}");
    }
}

/// With a length, the missing bytes show that the connection was lost. Without
/// one, the reply is complete as far as HTTP can tell and only its JSON is bad.
fn cut_off(error: &MunariumError, sized: bool) -> bool {
    if sized {
        matches!(error, MunariumError::Transport { .. }) && error.is_transient()
    } else {
        malformed(error)
    }
}

#[tokio::test]
async fn a_reply_cut_off_in_transit_fails_the_whole_read() {
    let first = page(0, json!([{"a": "1"}]), 2, true).to_string();
    let last = page(1, json!([{"a": "2"}]), 2, false).to_string();

    for sized in [true, false] {
        // First page cut off.
        let (got, seen) =
            read_and_count_raw(vec![raw_reply(200, &first, true, sized)], 0, Some(1)).await;
        let err = got.expect_err("first page cut");
        assert!(cut_off(&err, sized), "first sized={sized}: {err}");
        assert_eq!(seen, [target(0, 1)], "first sized={sized}");

        // Later page cut off.
        let (got, seen) = read_and_count_raw(
            vec![
                raw_reply(200, &first, false, true),
                raw_reply(200, &last, true, sized),
            ],
            0,
            Some(1),
        )
        .await;
        let err = got.expect_err("later page cut");
        assert!(cut_off(&err, sized), "later sized={sized}: {err}");
        assert_eq!(seen, [target(0, 1), target(1, 1)], "later sized={sized}");
    }
}

fn overloaded_503() -> Vec<u8> {
    let body = json!({
        "type": "https://munarium.ioka.io/problems/overloaded",
        "title": "overloaded",
        "status": 503,
        "detail": "shed before execution"
    })
    .to_string();
    raw_reply(503, &body, false, true)
}

#[tokio::test]
async fn a_retried_503_page_is_counted_once() {
    let first = page(0, json!([{"a": "1"}]), 2, true).to_string();
    let last = page(1, json!([{"a": "2"}]), 2, false).to_string();
    let (got, seen) = read_and_count_raw(
        vec![
            raw_reply(200, &first, false, true),
            overloaded_503(),
            raw_reply(200, &last, false, true),
        ],
        1,
        Some(1),
    )
    .await;
    assert_eq!(got.unwrap(), vec![json!({"a": "1"}), json!({"a": "2"})]);
    assert_eq!(seen, [target(0, 1), target(1, 1), target(1, 1)]);
}

#[tokio::test]
async fn exhausted_retries_fail_the_whole_read() {
    let first = page(0, json!([{"a": "1"}]), 2, true).to_string();
    let (got, seen) = read_and_count_raw(
        vec![
            raw_reply(200, &first, false, true),
            overloaded_503(),
            overloaded_503(),
        ],
        1,
        Some(1),
    )
    .await;
    let err = got.expect_err("retries exhausted");
    assert!(matches!(err, MunariumError::Overloaded { .. }), "{err:?}");
    assert!(err.is_transient());
    assert_eq!(seen, [target(0, 1), target(1, 1), target(1, 1)]);
}

#[tokio::test]
async fn a_malformed_page_is_not_retried_when_read_retries_are_enabled() {
    let first = page(0, json!([{"a": "1"}]), 2, true);
    let mut no_total = first.clone();
    no_total.as_object_mut().unwrap().remove("total");
    let (got, seen) = read_and_count_raw(
        vec![
            raw_reply(200, &no_total.to_string(), false, true),
            raw_reply(200, &first.to_string(), false, true),
        ],
        2,
        Some(1),
    )
    .await;
    let err = got.expect_err("malformed page");
    assert!(malformed(&err), "{err}");
    assert_eq!(seen, [target(0, 1)]);
}

#[tokio::test]
async fn dropping_an_in_flight_read_future_stops_further_requests() {
    for count_only in [false, true] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback");
        let base = format!("http://{}", listener.local_addr().expect("local addr"));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        let (second_started_tx, second_started_rx) = tokio::sync::oneshot::channel::<()>();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
        let first = raw_reply(
            200,
            &page(0, json!([{"a": "1"}]), 3, true).to_string(),
            false,
            true,
        );
        let second = raw_reply(
            200,
            &page(1, json!([{"a": "2"}]), 3, true).to_string(),
            false,
            true,
        );
        let server = tokio::spawn(async move {
            let mut second_started = Some(second_started_tx);
            let mut release = Some(release_rx);
            let mut index = 0usize;
            while let Ok((mut sock, _)) = listener.accept().await {
                let mut head = Vec::new();
                while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                    let mut chunk = [0u8; 1024];
                    match sock.read(&mut chunk).await {
                        Ok(n) if n > 0 => head.extend_from_slice(&chunk[..n]),
                        _ => return,
                    }
                }
                let head = String::from_utf8_lossy(&head).to_string();
                let target = head.split(' ').nth(1).unwrap_or_default().to_string();
                log.lock().unwrap().push(target);
                if index == 0 {
                    let _ = sock.write_all(&first).await;
                    let _ = sock.shutdown().await;
                } else if index == 1 {
                    if let Some(tx) = second_started.take() {
                        let _ = tx.send(());
                    }
                    if let Some(rx) = release.take() {
                        let _ = rx.await;
                    }
                    let _ = sock.write_all(&second).await;
                    let _ = sock.shutdown().await;
                }
                index += 1;
            }
        });

        let client = MunariumClient::rest(
            MunariumClientOptions::new(base)
                .token("devtoken")
                .uid("user-1")
                .read_retries(0),
        )
        .expect("client builds");

        let read_task = tokio::spawn(async move {
            if count_only {
                let _ = client.evidence.count_evidence_rows(ID, Some(1)).await;
            } else {
                let _ = client.evidence.all_evidence_rows(ID, Some(1)).await;
            }
        });

        tokio::time::timeout(std::time::Duration::from_secs(5), second_started_rx)
            .await
            .expect("second page started")
            .expect("signal");
        read_task.abort();
        let _ = read_task.await;
        let _ = release_tx.send(());
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        server.abort();
        assert_eq!(
            *seen.lock().unwrap(),
            vec![target(0, 1), target(1, 1)],
            "count_only={count_only}"
        );
    }
}

#[cfg(feature = "grpc")]
#[tokio::test]
async fn grpc_refuses_whole_table_helpers() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let base = format!("http://{}", listener.local_addr().expect("local addr"));
    let server = tokio::spawn(async move {
        if let Ok((_sock, _)) = listener.accept().await {
            std::future::pending::<()>().await;
        }
    });
    let client = MunariumClient::grpc(
        MunariumClientOptions::new(base)
            .token("devtoken")
            .uid("user-1"),
    )
    .await
    .expect("grpc client connects");

    let all_err = client
        .evidence
        .all_evidence_rows(ID, None)
        .await
        .expect_err("all_evidence_rows unsupported on gRPC");
    let count_err = client
        .evidence
        .count_evidence_rows(ID, None)
        .await
        .expect_err("count_evidence_rows unsupported on gRPC");
    server.abort();

    for err in [all_err, count_err] {
        assert!(
            matches!(&err, MunariumError::Unsupported { detail }
                if detail.contains("/v1/evidence/{id}/rows")),
            "{err:?}"
        );
    }
}
