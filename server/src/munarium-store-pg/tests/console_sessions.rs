// SPDX-License-Identifier: Apache-2.0
//! One set of checks for both stores of console sessions. The PostgreSQL part
//! needs an isolated MUNARIUM_TEST_DATABASE_URL.

use munarium_core::console_sessions::*;
use munarium_store_mem::console_sessions::MemConsoleSessions;
use munarium_store_pg::{console_sessions::PgConsoleSessions, PgStore};
use uuid::Uuid;

const LIMITS: Limits = Limits {
    idle: 600,
    max: 3_600,
};

fn unique(name: &str) -> String {
    format!("{name}-{}", Uuid::new_v4().simple())
}

fn session(tenant: &str, auth_kind: &'static str, subject: Option<&str>) -> NewSession {
    NewSession {
        handle_digest: unique("digest"),
        session_id: unique("cs"),
        tenant_id: tenant.into(),
        role: "view".into(),
        auth_kind,
        credential_digest: subject.map_or_else(|| unique("credential"), |_| String::new()),
        binding_secret: unique("secret"),
        created_by: "fixture".into(),
        issuer: subject.map(|_| "https://idp.example".into()),
        subject: subject.map(String::from),
        display_name: subject.map(|_| "Operator".into()),
        mapping_inputs: None,
    }
}

fn operator<'a>(tenant: &'a str, subject: &'a str, role: &'a str) -> Bearer<'a> {
    Bearer::Operator {
        identity: identity(tenant, subject),
        role,
        direct: false,
    }
}

fn identity<'a>(tenant: &'a str, subject: &'a str) -> Identity<'a> {
    Identity {
        tenant,
        issuer: "https://idp.example",
        subject,
    }
}

/// Create a proxy session and return its digest and ID. Without `nonce` the
/// challenge in force is answered.
async fn proxy(
    store: &dyn ConsoleSessionStore,
    tenant: &str,
    subject: &str,
) -> (String, String, Option<String>) {
    let new = session(tenant, "proxy", Some(subject));
    let (digest, id) = (new.handle_digest.clone(), new.session_id.clone());
    let challenge = store.reentry(identity(tenant, subject)).await.unwrap();
    let nonce = challenge.map(|c| c.nonce);
    let entry = Entry::Forwarded {
        nonce: nonce.as_deref(),
    };
    let created = store.create(new, LIMITS, entry).await.unwrap();
    assert!(matches!(created, Created::Yes), "{created:?}");
    (digest, id, nonce)
}

async fn check(store: &dyn ConsoleSessionStore) {
    let tenant = unique("sessions");
    let other = unique("other");

    // A token session: only its handle and a token bearer find it.
    let new = session(&tenant, "token", None);
    let (digest, id) = (new.handle_digest.clone(), new.session_id.clone());
    let (credential, secret) = (new.credential_digest.clone(), new.binding_secret.clone());
    let created = store.create(new, LIMITS, Entry::Plain).await.unwrap();
    assert!(matches!(created, Created::Yes));
    let found = store
        .resolve(&digest, Bearer::Token, LIMITS, false)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((&found.session_id, &found.tenant_id), (&id, &tenant));
    assert_eq!(found.credential_digest, credential);
    assert_eq!(found.binding_secret, secret);
    assert!(!found.bootstrap);
    for (handle, bearer) in [
        ("unknown", Bearer::Token),
        (digest.as_str(), operator(&tenant, "ann", "view")),
    ] {
        let found = store.resolve(handle, bearer, LIMITS, true).await.unwrap();
        assert!(found.is_none(), "{handle} {bearer:?}");
    }

    // Each limit of the replica ends a session before the recorded one.
    for limits in [Limits { idle: 0, ..LIMITS }, Limits { max: 0, ..LIMITS }] {
        let found = store.resolve(&digest, Bearer::Token, limits, false).await;
        assert!(found.unwrap().is_none(), "{limits:?}");
        let shown = store.get(&tenant, &id, limits).await.unwrap().unwrap();
        assert!(!shown.live && !shown.superseded, "{limits:?}");
    }
    // Looser limits do not extend it.
    let loose = Limits {
        idle: 86_400,
        max: 604_800,
    };
    let shown = store.get(&tenant, &id, loose).await.unwrap().unwrap();
    assert!(shown.live);
    assert_eq!(shown.idle_secs, 600);
    assert_eq!(
        shown.expires_at - shown.created_at,
        chrono::Duration::seconds(3_600)
    );

    // A proxy session belongs to one tenant, issuer and subject.
    let (named, named_id, _) = proxy(store, &tenant, "ann").await;
    for bearer in [
        Bearer::Token,
        operator(&other, "ann", "view"),
        operator(&tenant, "bob", "view"),
        operator(&tenant, "ann", "VIEW"),
        Bearer::Operator {
            identity: Identity {
                issuer: "https://other.example",
                ..identity(&tenant, "ann")
            },
            role: "view",
            direct: false,
        },
        Bearer::Operator {
            identity: identity(&tenant, "ann"),
            role: "view",
            direct: true,
        },
    ] {
        let found = store.resolve(&named, bearer, LIMITS, true).await.unwrap();
        assert!(found.is_none(), "{bearer:?}");
    }
    // Only a use records the role that the operator has now.
    for (touch, role) in [(false, "view"), (true, "mgmt")] {
        let bearer = operator(&tenant, "ann", "mgmt");
        let found = store.resolve(&named, bearer, LIMITS, touch).await.unwrap();
        assert_eq!(found.unwrap().role, role);
        let shown = store.get(&tenant, &named_id, LIMITS).await.unwrap();
        assert_eq!(shown.unwrap().role, role);
    }

    // Newest first, for one tenant.
    let ids = |rows: Vec<SessionRecord>| rows.into_iter().map(|r| r.session_id).collect::<Vec<_>>();
    let rows = store.list(&tenant, LIMITS, 10).await.unwrap();
    assert_eq!(rows[0].display_name.as_deref(), Some("Operator"));
    assert_eq!(rows[0].auth_kind, "proxy");
    assert_eq!(ids(rows), [named_id.clone(), id.clone()]);
    assert_eq!(
        ids(store.list(&tenant, LIMITS, 1).await.unwrap()),
        std::slice::from_ref(&named_id)
    );
    assert!(store.list(&other, LIMITS, 10).await.unwrap().is_empty());
    assert!(store.get(&other, &id, LIMITS).await.unwrap().is_none());

    // Revoking needs the tenant and works once.
    let revoke = |tenant, id| store.end(Target::Session { tenant, id }, SessionEnd::Revoked);
    assert!(revoke(&other, &named_id).await.unwrap().is_none());
    let nonce = revoke(&tenant, &named_id).await.unwrap().unwrap();
    assert!(revoke(&tenant, &named_id).await.unwrap().is_none());
    let bearer = operator(&tenant, "ann", "view");
    let ended = store.resolve(&named, bearer, LIMITS, true).await.unwrap();
    assert!(ended.is_none());
    let shown = store
        .get(&tenant, &named_id, LIMITS)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(shown.revoked_reason.as_deref(), Some("revoked"));
    assert!(shown.revoked_at.is_some() && !shown.live);

    // The same operator needs the nonce of this end, and it works once.
    let challenge = store.reentry(identity(&tenant, "ann")).await.unwrap();
    let challenge = challenge.unwrap();
    assert_eq!(challenge.end, Some(SessionEnd::Revoked));
    assert!(challenge.matches(Some(&nonce)) && !challenge.matches(None));
    for wrong in [None, Some("unrelated"), Some(new_reentry_nonce().as_str())] {
        let new = session(&tenant, "proxy", Some("ann"));
        let entry = Entry::Forwarded { nonce: wrong };
        let created = store.create(new, LIMITS, entry).await.unwrap();
        assert!(
            matches!(&created, Created::Blocked(Some(c)) if c.nonce == nonce),
            "{created:?}"
        );
    }
    let (again, _, answered) = proxy(store, &tenant, "ann").await;
    assert_eq!(answered.as_deref(), Some(nonce.as_str()));
    assert!(store
        .reentry(identity(&tenant, "ann"))
        .await
        .unwrap()
        .is_none());
    let entry = Entry::Forwarded {
        nonce: Some(&nonce),
    };
    let used = session(&tenant, "proxy", Some("ann"));
    let used = store.create(used, LIMITS, entry).await.unwrap();
    assert!(matches!(used, Created::Blocked(None)), "{used:?}");

    // Nobody else gets this challenge.
    for elsewhere in [
        identity(&other, "ann"),
        identity(&tenant, "bob"),
        Identity {
            issuer: "https://other.example",
            ..identity(&tenant, "ann")
        },
    ] {
        let challenge = store.reentry(elsewhere).await.unwrap();
        assert!(
            challenge.is_none_or(|c| c.end.is_none() && !c.matches(Some(&nonce))),
            "{elsewhere:?}"
        );
    }

    // The holder of a handle signs out without naming a tenant.
    let target = Target::Handle { digest: &again };
    assert!(store
        .end(target, SessionEnd::SignedOut)
        .await
        .unwrap()
        .is_some());
    let challenge = store.reentry(identity(&tenant, "ann")).await.unwrap();
    assert_eq!(challenge.unwrap().end, Some(SessionEnd::SignedOut));
}

#[tokio::test]
async fn memory() {
    let store = MemConsoleSessions::default();
    check(&store).await;

    // A use restarts the idle time. Looking at the session does not.
    let (digest, ..) = proxy(&store, "clock", "ann").await;
    for (touch, seconds, live) in [(true, 599, true), (false, 599, true), (false, 1, false)] {
        store.advance_clock(seconds);
        let bearer = operator("clock", "ann", "view");
        let found = store.resolve(&digest, bearer, LIMITS, touch).await.unwrap();
        assert_eq!(found.is_some(), live, "{touch} {seconds}");
    }

    // Direct sign-in is not available without PostgreSQL.
    let mut direct = session("clock", "oidc", Some("ann"));
    direct.mapping_inputs = Some(serde_json::json!({}));
    let created = store.create(direct, LIMITS, Entry::Plain).await.unwrap();
    assert!(matches!(created, Created::Unavailable));
    assert!(store.mapping_inputs(&digest).await.is_err());
}

#[tokio::test]
async fn postgres() {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        eprintln!("UNAVAILABLE: requires a disposable MUNARIUM_TEST_DATABASE_URL");
        return;
    };
    let pool = PgStore::connect(&url, "sessions-fixture")
        .await
        .unwrap()
        .pool()
        .clone();
    let environment = unique("sessions-fixture");
    let store = PgConsoleSessions::new(pool.clone(), environment.clone());

    // A fleet that is not enabled takes no session.
    let refused = session("fleet", "token", None);
    let refused = store.create(refused, LIMITS, Entry::Plain).await.unwrap();
    assert!(matches!(refused, Created::Unavailable));
    sqlx::query(
        "INSERT INTO console_fleet_mode (environment_id, mode, epoch, changed_by)
         VALUES ($1, 'enabled', 0, 'fixture')",
    )
    .bind(&environment)
    .execute(&pool)
    .await
    .unwrap();
    check(&store).await;

    // A bootstrap session is used with a token. A direct one belongs to a
    // named operator and keeps its claims as long as it lasts.
    let mut bootstrap = session("tenant-default", "bootstrap", None);
    bootstrap.role = "mgmt".into();
    let id = bootstrap.session_id.clone();
    let handle = bootstrap.handle_digest.clone();
    store.create(bootstrap, LIMITS, Entry::Plain).await.unwrap();
    let found = store.resolve(&handle, Bearer::Token, LIMITS, true).await;
    assert!(found.unwrap().unwrap().bootstrap);
    let shown = store.get("tenant-default", &id, LIMITS).await.unwrap();
    assert_eq!(shown.unwrap().auth_kind, "bootstrap");

    let tenant = unique("kinds");
    let claims = serde_json::json!({"sub": "ann"});
    let mut direct = session(&tenant, "oidc", Some("ann"));
    direct.mapping_inputs = Some(claims.clone());
    let (handle, id) = (direct.handle_digest.clone(), direct.session_id.clone());
    store.create(direct, LIMITS, Entry::Plain).await.unwrap();
    assert_eq!(store.mapping_inputs(&handle).await.unwrap(), Some(claims));
    for direct in [false, true] {
        let bearer = Bearer::Operator {
            identity: identity(&tenant, "ann"),
            role: "view",
            direct,
        };
        let found = store.resolve(&handle, bearer, LIMITS, true).await.unwrap();
        assert_eq!(found.is_some(), direct);
    }
    let shown = store.get(&tenant, &id, LIMITS).await.unwrap().unwrap();
    assert_eq!(shown.auth_kind, "oidc");

    // Its end leaves no challenge for forwarded tokens.
    let target = Target::Session {
        tenant: &tenant,
        id: &id,
    };
    assert!(store
        .end(target, SessionEnd::Revoked)
        .await
        .unwrap()
        .is_some());
    assert!(store.mapping_inputs(&handle).await.unwrap().is_none());
    let challenge = store.reentry(identity(&tenant, "ann")).await.unwrap();
    assert!(challenge.is_none());

    // A later epoch of the fleet honours no earlier session.
    let old = session(&tenant, "token", None);
    let (handle, id) = (old.handle_digest.clone(), old.session_id.clone());
    store.create(old, LIMITS, Entry::Plain).await.unwrap();
    sqlx::query("UPDATE console_fleet_mode SET epoch = 1 WHERE environment_id = $1")
        .bind(&environment)
        .execute(&pool)
        .await
        .unwrap();
    let found = store.resolve(&handle, Bearer::Token, LIMITS, true).await;
    assert!(found.unwrap().is_none());
    let shown = store.get(&tenant, &id, LIMITS).await.unwrap().unwrap();
    assert!(shown.superseded && !shown.live);
}
