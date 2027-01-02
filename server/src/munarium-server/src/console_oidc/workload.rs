// SPDX-License-Identifier: Apache-2.0
//! Identity tokens of cloud workloads. No secret proves the caller before the
//! issuer is asked for its keys, so all requests share one short-lived copy.
use super::*;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde_json::Value;
use std::sync::{Arc, Mutex as SyncMutex, PoisonError};
use tokio::sync::watch;

/// Age limit of the keys, counted from the start of their fetch.
const FRESH: Duration = Duration::from_secs(10);
/// Pause between fetches while the issuer does not answer.
const PAUSE: Duration = Duration::from_secs(1);

type Keys = Result<Arc<JwkSet>, Refusal>;

struct Fetch {
    started: Instant,
    outcome: watch::Receiver<Option<Keys>>,
}

impl Fetch {
    fn usable(&self) -> bool {
        let age = self.started.elapsed();
        match &*self.outcome.borrow() {
            // A fetch in progress. It is closed without a result only when
            // its task ended unexpectedly.
            None => self.outcome.has_changed().is_ok(),
            Some(Ok(_)) => age < FRESH,
            Some(Err(_)) => age < PAUSE,
        }
    }
}

pub(crate) struct WorkloadIssuer {
    verifier: Verifier,
    fetch: SyncMutex<Option<Fetch>>,
}

/// A token whose signature, issuer, audience and times were accepted.
pub(crate) struct WorkloadToken {
    pub(crate) issued_at: i64,
    pub(crate) expires_at: i64,
    pub(crate) claims: Value,
}

impl WorkloadToken {
    pub(crate) fn check_clock(&self, now: i64, max_age: i64) -> Result<(), Refusal> {
        if self.expires_at <= now {
            return Err(Refusal::Expired);
        }
        if !(now - max_age..=now + 60).contains(&self.issued_at) {
            return Err(Refusal::Age);
        }
        Ok(())
    }
}

/// Issuer and subject as the token states them. They only select a binding.
/// Nothing may be granted on them before [`WorkloadIssuer::verify`].
pub(crate) fn claimed_identity(token: &str) -> Option<(String, String)> {
    #[derive(Deserialize)]
    struct Claimed {
        iss: String,
        sub: String,
    }
    if token.len() > MAX_TOKEN {
        return None;
    }
    let mut parts = token.split('.');
    let (_, payload, _) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() {
        return None;
    }
    let claimed: Claimed = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload).ok()?).ok()?;
    Some((claimed.iss, claimed.sub))
}

impl WorkloadIssuer {
    pub(crate) fn new(verifier: Verifier) -> Arc<Self> {
        Arc::new(Self {
            verifier,
            fetch: SyncMutex::default(),
        })
    }

    pub(crate) fn audience(&self) -> &str {
        &self.verifier.audience
    }

    /// At most one fetch runs at a time and everybody waits for that one. It
    /// continues when the request that started it is cancelled.
    async fn keys(self: &Arc<Self>) -> Keys {
        let mut outcome = {
            let mut current = self.fetch.lock().unwrap_or_else(PoisonError::into_inner);
            match current.as_ref().filter(|fetch| fetch.usable()) {
                Some(fetch) => fetch.outcome.clone(),
                None => {
                    let (done, outcome) = watch::channel(None);
                    let issuer = self.clone();
                    tokio::spawn(async move {
                        let keys = issuer.verifier.fetch_keys(true).await.map(Arc::new);
                        if keys.is_err() {
                            tracing::warn!("workload issuer key fetch failed");
                        }
                        done.send_replace(Some(keys));
                    });
                    *current = Some(Fetch {
                        started: Instant::now(),
                        outcome: outcome.clone(),
                    });
                    outcome
                }
            }
        };
        let keys = outcome
            .wait_for(Option::is_some)
            .await
            .map_err(|_| Refusal::KeysUnavailable)?
            .clone();
        keys.unwrap_or(Err(Refusal::KeysUnavailable))
    }

    /// The authorized party is left to the caller, whose binding names it.
    pub(crate) async fn verify(
        self: &Arc<Self>,
        token: &str,
        max_age: i64,
    ) -> Result<WorkloadToken, Refusal> {
        let (token, alg, kid) = read_token(token, true)?;
        let keys = self.keys().await?;
        let key = Verifier::matching_key(&keys, &kid, alg, true)?;
        let claims: Value = self.verifier.signed_claims(&token, &key, true)?;
        if sole_audience(&claims["aud"]) != Some(self.audience()) {
            return Err(Refusal::Audience);
        }
        let time = |name: &str| claims[name].as_i64().ok_or(Refusal::Invalid);
        let verified = WorkloadToken {
            issued_at: time("iat")?,
            expires_at: time("exp")?,
            claims,
        };
        verified.check_clock(chrono::Utc::now().timestamp(), max_age)?;
        Ok(verified)
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::Issuer;
    use super::*;
    use axum::{http::StatusCode, routing::get, Json, Router};
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::Semaphore;

    const AUDIENCE: &str = "workload-test";

    impl WorkloadIssuer {
        /// Let the present keys or the last failure grow older.
        fn grow_older(&self, by: Duration) {
            let mut fetch = self.fetch.lock().unwrap();
            fetch.as_mut().unwrap().started -= by;
        }
    }

    /// Serves replaceable keys. Each answer waits for one permit.
    struct Keys {
        served: Arc<SyncMutex<Option<Value>>>,
        requests: Arc<AtomicUsize>,
        gate: Arc<Semaphore>,
        task: tokio::task::JoinHandle<()>,
    }

    impl Drop for Keys {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    impl Keys {
        async fn start(issuer: &Issuer, open: bool) -> (Self, Arc<WorkloadIssuer>) {
            let served = Arc::new(SyncMutex::new(Some(issuer.keys.clone())));
            let requests = Arc::new(AtomicUsize::new(0));
            let gate = Arc::new(Semaphore::new(if open { 1000 } else { 0 }));
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/keys", listener.local_addr().unwrap());
            let (keys, count, permits) = (served.clone(), requests.clone(), gate.clone());
            let answer = move || {
                let (keys, count, permits) = (keys.clone(), count.clone(), permits.clone());
                async move {
                    count.fetch_add(1, Ordering::SeqCst);
                    permits.acquire().await.unwrap().forget();
                    let keys = keys.lock().unwrap().clone();
                    keys.map(Json).ok_or(StatusCode::INTERNAL_SERVER_ERROR)
                }
            };
            let router = Router::new().route("/keys", get(answer));
            let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
            let verifier = Verifier::new(
                issuer.url.clone(),
                AUDIENCE.into(),
                Some(url),
                &munarium_providers::outbound::OutboundPolicy::plaintext_allowed(),
            )
            .unwrap();
            let keys = Self {
                served,
                requests,
                gate,
                task,
            };
            (keys, WorkloadIssuer::new(verifier))
        }

        fn requests(&self) -> usize {
            self.requests.load(Ordering::SeqCst)
        }

        async fn asked(&self, times: usize) {
            tokio::time::timeout(Duration::from_secs(30), async {
                while self.requests() < times {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .unwrap();
        }
    }

    fn token(issuer: &Issuer, signer: &Issuer, kid: &str) -> String {
        let mut claims = issuer.claims("job");
        claims["aud"] = json!([AUDIENCE]);
        signer.sign(&claims, kid)
    }

    async fn code(issuer: &Arc<WorkloadIssuer>, token: &str) -> &'static str {
        match issuer.verify(token, 600).await {
            Ok(_) => "accepted",
            Err(reason) => reason.code(),
        }
    }

    /// Tokens with a wrong signature neither multiply the requests to the
    /// issuer nor keep the right token from being accepted.
    #[tokio::test]
    async fn waiting_requests_share_one_key_fetch() {
        let (issuer, other) = (Issuer::start().await, Issuer::start().await);
        let (keys, verifier) = Keys::start(&issuer, false).await;
        let wrong = token(&issuer, &other, "issuer-key");
        let right = token(&issuer, &issuer, "issuer-key");
        let mut refused = tokio::task::JoinSet::new();
        for _ in 0..40 {
            let (verifier, wrong) = (verifier.clone(), wrong.clone());
            refused.spawn(async move { code(&verifier, &wrong).await });
        }
        keys.asked(1).await;
        let accepted = {
            let (verifier, right) = (verifier.clone(), right.clone());
            tokio::spawn(async move { code(&verifier, &right).await })
        };
        tokio::task::yield_now().await;
        keys.gate.add_permits(1000);
        assert_eq!(accepted.await.unwrap(), "accepted");
        while let Some(outcome) = refused.join_next().await {
            assert_eq!(outcome.unwrap(), "token_invalid");
        }
        for _ in 0..20 {
            assert_eq!(code(&verifier, &wrong).await, "token_invalid");
            let unknown = token(&issuer, &issuer, "unknown");
            assert_eq!(code(&verifier, &unknown).await, "unknown_key");
        }
        assert_eq!(code(&verifier, &right).await, "accepted");
        assert_eq!(keys.requests(), 1);
        verifier.grow_older(FRESH);
        assert_eq!(code(&verifier, &right).await, "accepted");
        assert_eq!(keys.requests(), 2);
    }

    #[tokio::test]
    async fn a_cancelled_request_leaves_the_fetch_to_the_others() {
        let issuer = Issuer::start().await;
        let (keys, verifier) = Keys::start(&issuer, false).await;
        let right = token(&issuer, &issuer, "issuer-key");
        for _ in 0..10 {
            let (verifier, right) = (verifier.clone(), right.clone());
            let request = tokio::spawn(async move { code(&verifier, &right).await });
            keys.asked(1).await;
            request.abort();
            assert!(request.await.unwrap_err().is_cancelled());
        }
        keys.gate.add_permits(1000);
        assert_eq!(code(&verifier, &right).await, "accepted");
        assert_eq!(keys.requests(), 1);
    }

    #[tokio::test]
    async fn a_rotated_key_counts_as_soon_as_the_keys_are_read_again() {
        let (issuer, next) = (Issuer::start().await, Issuer::start().await);
        let (keys, verifier) = Keys::start(&issuer, true).await;
        let old = token(&issuer, &issuer, "issuer-key");
        let new = token(&issuer, &next, "next");
        assert_eq!(code(&verifier, &old).await, "accepted");
        let mut rotated = next.keys.clone();
        rotated["keys"][0]["kid"] = json!("next");
        *keys.served.lock().unwrap() = Some(rotated);
        assert_eq!(code(&verifier, &new).await, "unknown_key");
        verifier.grow_older(FRESH);
        assert_eq!(code(&verifier, &new).await, "accepted");
        assert_eq!(code(&verifier, &old).await, "unknown_key");
    }

    #[tokio::test]
    async fn nothing_is_accepted_without_recent_keys() {
        let issuer = Issuer::start().await;
        let (keys, verifier) = Keys::start(&issuer, true).await;
        let right = token(&issuer, &issuer, "issuer-key");
        assert_eq!(code(&verifier, &right).await, "accepted");
        let working = keys.served.lock().unwrap().take();
        // The keys read before do not count once they are too old.
        verifier.grow_older(FRESH);
        assert_eq!(code(&verifier, &right).await, "issuer_keys_unavailable");
        assert_eq!(code(&verifier, &right).await, "issuer_keys_unavailable");
        assert!(keys.requests() <= 3, "{}", keys.requests());
        *keys.served.lock().unwrap() = working;
        verifier.grow_older(PAUSE);
        assert_eq!(code(&verifier, &right).await, "accepted");
    }

    #[tokio::test]
    async fn claims_are_checked_after_the_signature() {
        let (issuer, other) = (Issuer::start().await, Issuer::start().await);
        let (_keys, verifier) = Keys::start(&issuer, true).await;
        let now = chrono::Utc::now().timestamp();
        let cases = [
            ("iat", json!(now), "accepted"),
            ("iat", json!(now - 590), "accepted"),
            ("iat", json!(now - 700), "token_age"),
            ("iat", json!(now + 120), "token_age"),
            ("iat", Value::Null, "token_invalid"),
            ("exp", json!(now - 1), "token_expired"),
            ("exp", json!(now - 120), "token_expired"),
            ("nbf", json!(now + 300), "token_invalid"),
            ("aud", json!("other"), "wrong_audience"),
            ("aud", json!([AUDIENCE, "other"]), "wrong_audience"),
            ("iss", json!("https://other.example"), "wrong_issuer"),
        ];
        for (name, value, expected) in cases {
            let mut claims = issuer.claims("job");
            claims["aud"] = json!(AUDIENCE);
            claims["exp"] = json!(now + 3600);
            claims[name] = value;
            let signed = issuer.sign(&claims, "issuer-key");
            assert_eq!(code(&verifier, &signed).await, expected, "{name}");
            let unsigned = other.sign(&claims, "issuer-key");
            assert_eq!(code(&verifier, &unsigned).await, "token_invalid", "{name}");
        }
        let mut claims = issuer.claims("job");
        claims["aud"] = json!(AUDIENCE);
        claims["iat"] = json!(now - 3000);
        let signed = issuer.sign(&claims, "issuer-key");
        assert!(verifier.verify(&signed, 3600).await.is_ok());
        assert!(verifier.verify(&signed, 600).await.is_err());
    }

    #[test]
    fn the_stated_identity_needs_a_complete_token() {
        let encode = |v: Value| URL_SAFE_NO_PAD.encode(v.to_string());
        let payload = encode(json!({"iss":"https://a.example","sub":"job"}));
        assert_eq!(
            claimed_identity(&format!("e30.{payload}.c2ln")),
            Some(("https://a.example".into(), "job".into()))
        );
        for other in [
            format!("key-1.{payload}"),
            format!("e30.{payload}.c2ln.more"),
            format!("e30.{}.c2ln", encode(json!({"iss":"https://a.example"}))),
            "e30.not-json.c2ln".to_string(),
            "x".repeat(MAX_TOKEN + 1),
        ] {
            assert_eq!(claimed_identity(&other), None);
        }
    }
}
