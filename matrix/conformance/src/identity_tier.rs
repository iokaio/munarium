// SPDX-License-Identifier: Apache-2.0
//! Operator identity over real HTTP (1.6.0).
//!
//! The verification cases (issuer, audience, expiry, signature, key id,
//! mapping, tenant, roles, the journal actor) are asserted in the server
//! crate against a locally generated issuer, at the assembled router. What
//! they cannot prove is that the DEPLOYED service, behind whatever ingress
//! and proxy a deployment puts in front of it, still never takes an identity
//! from a plain header and never accepts an operator token on its own. Those
//! two properties need no issuer, so they run against any stack.
//!
//! The last scenario here shows that refusals are journaled and returned by
//! the refusals filter over the wire (M-02).
//!
//! Gated on `MUNARIUM_MATRIX_TEST_HTTP` like every other HTTP scenario, and
//! it says so out loud when skipped.

#![cfg(test)]

use crate::transport::http_client as client;
use crate::Tier;

fn base() -> Option<(String, String)> {
    match crate::tier() {
        Tier::Http { url, token, .. } => Some((url, token.unwrap_or_else(|| "mxdev".into()))),
        _ => {
            println!(
                "SKIPPED: MUNARIUM_MATRIX_TEST_HTTP is not set, so nothing was tested. \
                 Run `test.ps1 -BlackBox` to exercise this tier."
            );
            None
        }
    }
}

/// The mgmt token: it can read but never write, which is the role an
/// identity header would try to raise.
fn mgmt_token() -> String {
    std::env::var("MUNARIUM_MATRIX_TEST_MGMT_TOKEN").unwrap_or_else(|_| "mxmgmt".into())
}

/// A JWT-shaped value. It verifies nowhere; a header that granted on shape
/// alone would still be caught.
const FAKE_JWT: &str = "eyJhbGciOiJSUzI1NiIsImtpZCI6ImsxIn0.eyJzdWIiOiJvcC1hZG1pbiJ9.c2ln";

const SPOOF: [(&str, &str); 9] = [
    ("x-forwarded-user", "op-admin"),
    ("x-forwarded-email", "admin@example.test"),
    ("x-forwarded-preferred-username", "op-admin"),
    ("x-forwarded-groups", "grp-admins"),
    ("x-forwarded-access-token", FAKE_JWT),
    ("x-auth-request-user", "op-admin"),
    ("x-auth-request-email", "admin@example.test"),
    ("x-remote-user", "op-admin"),
    ("remote-user", "op-admin"),
];

fn spoofed(mut req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
    for (k, v) in SPOOF {
        req = req.header(k, v);
    }
    req
}

/// Plain identity headers grant nothing: alone they are unauthenticated, and
/// beside a mgmt token they neither name an operator nor let it write.
#[tokio::test]
#[ignore = "needs MUNARIUM_MATRIX_TEST_HTTP"]
async fn identity_plain_forwarded_headers_grant_nothing() {
    let Some((url, _)) = base() else { return };
    let resp = spoofed(client().get(format!("{url}/v1/whoami")))
        .send()
        .await
        .expect("Matrix answers");
    assert_eq!(resp.status(), reqwest::StatusCode::UNAUTHORIZED);

    let resp = spoofed(client().get(format!("{url}/v1/whoami")))
        .bearer_auth(mgmt_token())
        .send()
        .await
        .expect("Matrix answers");
    assert_eq!(
        resp.status(),
        reqwest::StatusCode::OK,
        "set MUNARIUM_MATRIX_TEST_MGMT_TOKEN to this deployment's mgmt token"
    );
    let who: serde_json::Value = resp.json().await.expect("whoami JSON");
    assert_eq!(who["operator"], false, "{who}");
    assert!(who.get("subject").is_none(), "{who}");
    assert_eq!(who["roles"], serde_json::json!(["mgmt"]), "{who}");

    let resp = spoofed(client().post(format!("{url}/v1/assets/validate")))
        .bearer_auth(mgmt_token())
        .body("x: 1")
        .send()
        .await
        .expect("Matrix answers");
    assert!(
        resp.status().is_success(),
        "validate is a read for any role"
    );
    let resp = spoofed(client().post(format!("{url}/v1/assets")))
        .bearer_auth(mgmt_token())
        .body("x: 1")
        .send()
        .await
        .expect("Matrix answers");
    assert_eq!(
        resp.status(),
        reqwest::StatusCode::FORBIDDEN,
        "a mgmt token with spoofed identity headers must not write"
    );
}

/// An operator token is never a credential on its own, and never ignored:
/// without a service token it is 401; beside one it is verified (and this
/// one fails) or, where operator auth is off, refused as not configured.
#[tokio::test]
#[ignore = "needs MUNARIUM_MATRIX_TEST_HTTP"]
async fn identity_an_operator_token_is_never_a_credential_alone() {
    let Some((url, rw)) = base() else { return };
    let resp = client()
        .get(format!("{url}/v1/whoami"))
        .header("x-munarium-operator-token", FAKE_JWT)
        .send()
        .await
        .expect("Matrix answers");
    assert_eq!(resp.status(), reqwest::StatusCode::UNAUTHORIZED);

    let resp = client()
        .get(format!("{url}/v1/whoami"))
        .bearer_auth(FAKE_JWT)
        .send()
        .await
        .expect("Matrix answers");
    assert_eq!(resp.status(), reqwest::StatusCode::UNAUTHORIZED);

    // Beside an rw service token, a forged operator token must not be
    // dropped and the request served as rw.
    let resp = client()
        .post(format!("{url}/v1/assets"))
        .bearer_auth(rw)
        .header("x-munarium-operator-token", FAKE_JWT)
        .body("x: 1")
        .send()
        .await
        .expect("Matrix answers");
    let status = resp.status();
    let body: serde_json::Value = resp.json().await.unwrap_or_default();
    let code = body["refusal"]["code"].as_str().unwrap_or_default();
    assert!(
        (status == reqwest::StatusCode::BAD_REQUEST && code == "operator_auth_not_configured")
            || (status == reqwest::StatusCode::UNAUTHORIZED && code == "operator_token_invalid"),
        "a forged operator token must be refused, got {status} {body}"
    );
}

/// Refusals are visible over the wire (1.6.0, M-02): a write refused before
/// it did anything, and a write refused by a role check, each leave a journal
/// row with a code that `GET /v1/journal?refusals=true` returns. The source
/// name is unique to the run, so a row from an earlier run cannot satisfy it.
#[tokio::test]
#[ignore = "needs MUNARIUM_MATRIX_TEST_HTTP"]
async fn journal_a_refused_write_is_visible_with_its_code() {
    let Some((url, rw)) = base() else { return };
    let name = format!(
        "absent-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let request_id = format!("conf-{name}");

    let resp = client()
        .post(format!("{url}/v1/datasources/{name}/probe"))
        .bearer_auth(&rw)
        .header("x-munarium-request-id", &request_id)
        .send()
        .await
        .expect("Matrix answers");
    assert!(
        resp.status().is_client_error(),
        "probing an unregistered source is refused, got {}",
        resp.status()
    );
    let resp = client()
        .post(format!("{url}/v1/datasources/{name}/sync"))
        .bearer_auth(mgmt_token())
        .header("x-munarium-request-id", &request_id)
        .send()
        .await
        .expect("Matrix answers");
    assert_eq!(
        resp.status(),
        reqwest::StatusCode::FORBIDDEN,
        "mgmt cannot write"
    );

    let resp = client()
        .get(format!("{url}/v1/journal?refusals=true&source={name}"))
        .bearer_auth(mgmt_token())
        .send()
        .await
        .expect("Matrix answers");
    assert!(resp.status().is_success(), "{}", resp.status());
    let body: serde_json::Value = resp.json().await.expect("journal JSON");
    let entries = body["entries"].as_array().expect("entries");
    let code = |kind: &str| {
        entries
            .iter()
            .find(|e| e["kind"] == kind && e["request_id"] == request_id.as_str())
            .and_then(|e| e["refusal_code"].as_str())
            .map(String::from)
    };
    assert_eq!(code("probe").as_deref(), Some("not_covered"), "{body}");
    assert_eq!(
        code("schedule_sync").as_deref(),
        Some("forbidden"),
        "{body}"
    );
    assert!(entries.iter().all(|e| e["outcome"] == "refused"), "{body}");
}
