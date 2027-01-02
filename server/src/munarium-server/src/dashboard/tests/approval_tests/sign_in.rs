// SPDX-License-Identifier: Apache-2.0
//! Two replicas on a database of their own, because the requirement counts
//! for every environment of a database.
use super::*;
use crate::{config::StaticRole, sign_in_settings as settings};

const KEY: &str = settings::KEY;

/// The operator file with more rules after the two people who decide.
fn rules(tenant: &str, more: &str) -> String {
    format!(
        "version: 1
approvals: [{KEY}]
roles:
  - {{name: author, permissions: [approvals.read, approval.file, {KEY}]}}
  - {{name: checker, permissions: [approvals.read, approval.approve, {KEY}]}}
  - {{name: auditor, permissions: [approvals.read, audit.read]}}
  - {{name: reader, permissions: [approvals.read]}}
operators:
  - {{match: {{subject: proposer}}, tenant: {tenant}, server: author}}
  - {{match: {{subject: reviewer}}, tenant: {tenant}, server: checker}}
  - {{match: {{subject: manager}}, tenant: {tenant}, server: mgmt}}
{more}"
    )
}

struct Replicas {
    f: Fixture,
    other: Arc<AppState>,
    config: crate::config::Config,
}

impl Replicas {
    /// Two started replicas that list the name. Nothing is approved yet.
    async fn listed(more: &str) -> Option<(impl Drop, Self)> {
        let (db, mut config) = crate::datastore_jobs::drain_tests::isolated_postgres().await?;
        let tenant = "sign-in".to_owned();
        config.auth = AuthMode::Static(vec![("m".into(), tenant.clone(), StaticRole::Mgmt)]);
        config.db_max_conns = 4;
        let issuer = Issuer::start().await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("operators.yaml");
        let rules = rules(&tenant, more);
        std::fs::write(&path, &rules).unwrap();
        let fleet = test_fleet();
        let state = replica(&issuer, &config, &path, true, &fleet)
            .await
            .unwrap();
        let other = replica(&issuer, &config, &path, true, &fleet)
            .await
            .unwrap();
        assert!(matches!(
            crate::replica_fleet::enable(state.pg_pool().unwrap(), &fleet, 2, "test")
                .await
                .unwrap(),
            crate::replica_fleet::Change::Changed(_)
        ));
        let f = Fixture {
            _dir: dir,
            path,
            issuer,
            tenant,
            state,
            rules,
        };
        Some((db, Self { f, other, config }))
    }

    /// The same, after two people approved the settings.
    async fn in_force(more: &str) -> Option<(impl Drop, Self)> {
        let (db, r) = Self::listed(more).await?;
        r.approve().await;
        Some((db, r))
    }

    /// Both replicas compare their settings, and two people approve them.
    async fn approve(&self) {
        self.decide_as(&[&self.f.state, &self.other]).await;
    }

    async fn decide_as(&self, live: &[&Arc<AppState>]) {
        for state in live {
            crate::replica_fleet::beat(state).await.unwrap();
        }
        let (first, second) = (
            self.f.login("proposer", "staff-1").await,
            self.f.login("reviewer", "staff-2").await,
        );
        let (url, digest) = self.f.file(&first, &second, self.command()).await;
        let response = self.f.decide(&second, &url, &digest, "approve").await;
        assert_eq!(response.status(), StatusCode::OK);
    }

    fn command(&self) -> Value {
        let capability = self.f.state.console.sign_in.capability().unwrap();
        json!({"action": KEY, "settings": capability.split_once('/').unwrap().1})
    }

    fn write(&self, more: &str) {
        std::fs::write(&self.f.path, rules(&self.f.tenant, more)).unwrap();
    }

    /// What a fresh sign-in gives on each of the two replicas.
    async fn visit(&self, subject: &str, page: &str) -> [StatusCode; 2] {
        let token = self
            .f
            .issuer
            .sign(&self.f.issuer.claims(subject), "issuer-key");
        let mut out = [StatusCode::IM_A_TEAPOT; 2];
        for (state, status) in [&self.f.state, &self.other].into_iter().zip(&mut out) {
            *status = proxy_request(state, page, Some(&token), None, None)
                .await
                .status();
        }
        out
    }

    async fn visit_on(&self, state: &Arc<AppState>, subject: &str) -> StatusCode {
        let claims = self.f.issuer.claims(subject);
        let token = self.f.issuer.sign(&claims, "issuer-key");
        // This replica has no approvals page.
        proxy_request(state, "/admin/tokens", Some(&token), None, None)
            .await
            .status()
    }

    /// A replica whose own file did not list the name when it started.
    async fn nameless(&self) -> Arc<AppState> {
        let text = self.f.rules.replace(&format!("approvals: [{KEY}]"), "");
        std::fs::write(&self.f.path, text).unwrap();
        let fleet = self.f.state.fleet.environment();
        let state = self.restart(&self.config, true, &fleet).await.unwrap();
        std::fs::write(&self.f.path, &self.f.rules).unwrap();
        state
    }

    /// The heartbeat of a replica expired this many seconds ago.
    async fn expire(&self, state: &AppState, seconds: i32) {
        sqlx::query(
            "UPDATE server_replica_heartbeats SET expires_at = now() - make_interval(secs => $2)
              WHERE replica_id = $1",
        )
        .bind(&state.fleet.replica_id)
        .bind(f64::from(seconds))
        .execute(self.f.state.pg_pool().unwrap())
        .await
        .unwrap();
    }

    async fn restart(
        &self,
        config: &crate::config::Config,
        token_sign_in: bool,
        fleet: &str,
    ) -> munarium_core::Result<Arc<AppState>> {
        replica(&self.f.issuer, config, &self.f.path, token_sign_in, fleet).await
    }
}

async fn replica(
    issuer: &Issuer,
    config: &crate::config::Config,
    path: &std::path::Path,
    token_sign_in: bool,
    fleet: &str,
) -> munarium_core::Result<Arc<AppState>> {
    let state = proxy_test_state(issuer, config.clone(), path, token_sign_in).await;
    state.fleet.set_environment(fleet);
    // As `Listeners::run`: a start that is refused signs off.
    crate::quotas::initialize(&state, "").await?;
    if let Err(error) = settings::startup(&state).await {
        crate::replica_fleet::sign_off(&state).await;
        return Err(error);
    }
    Ok(state)
}

const PAGE: &str = "/admin/approvals";

#[tokio::test]
async fn two_person_sign_in_begins_when_every_replica_has_the_same_settings() {
    let Some((_db, r)) = Replicas::listed("").await else {
        return;
    };
    let f = &r.f;
    let pool = f.state.pg_pool().unwrap();
    let first = f.login("proposer", "staff-1").await;
    let second = f.login("reviewer", "staff-2").await;
    let manager = f.login("manager", "staff-3").await;
    let command = r.command();
    let try_file = |person: &Person| {
        let (command, url) = (command.to_string(), PAGE);
        let person = Person {
            token: person.token.clone(),
            handle: person.handle.clone(),
            csrf: person.csrf.clone(),
        };
        async move {
            let fields = [("reason", "start"), ("command", command.as_str())];
            f.act(&person, url, &fields).await.status()
        }
    };
    // A replica without this capability, then one that stopped without
    // signing off, then one with other settings.
    let fleet = f.state.fleet.environment();
    sqlx::query("UPDATE server_replica_heartbeats SET capabilities = '{}' WHERE replica_id = $1")
        .bind(&r.other.fleet.replica_id)
        .execute(pool)
        .await
        .unwrap();
    assert_eq!(try_file(&first).await, StatusCode::CONFLICT);
    // Its capability is back, so only the expired heartbeat is left.
    crate::replica_fleet::beat(&r.other).await.unwrap();
    r.expire(&r.other, 1).await;
    assert_eq!(try_file(&first).await, StatusCode::CONFLICT);
    r.write("  - {match: {subject: newcomer}, tenant: sign-in, server: mgmt}\n");
    crate::replica_fleet::beat(&r.other).await.unwrap();
    assert_eq!(try_file(&first).await, StatusCode::CONFLICT);
    // Until the decision the operator file alone counts, as before.
    assert_eq!(r.visit("newcomer", PAGE).await, [StatusCode::OK; 2]);
    r.write("");
    crate::replica_fleet::beat(&r.other).await.unwrap();
    // A third replica whose file lacks the name counts as soon as it has
    // started, before its regular heartbeat.
    let nameless = r.nameless().await;
    assert_eq!(try_file(&first).await, StatusCode::CONFLICT);
    let page = settings::page(&f.state, pool, &f.tenant).await.unwrap();
    assert!(page.contains(&nameless.fleet.replica_id), "{page}");
    crate::replica_fleet::sign_off(&nameless).await;
    // The permission has to be given by name.
    assert_eq!(try_file(&manager).await, StatusCode::FORBIDDEN);
    let (url, digest) = f.file(&first, &second, command.clone()).await;
    for person in [&first, &manager] {
        let refused = f.decide(person, &url, &digest, "approve").await;
        assert_eq!(refused.status(), StatusCode::FORBIDDEN);
    }
    // A replica that falls silent before the decision stops it as well.
    r.expire(&r.other, 1).await;
    let stale = f.decide(&second, &url, &digest, "approve").await;
    assert_eq!(stale.status(), StatusCode::CONFLICT);
    crate::replica_fleet::beat(&r.other).await.unwrap();
    assert_eq!(
        settings::undecided(&f.state).await.unwrap().unwrap(),
        1,
        "the name alone does not start the requirement"
    );
    let done = f.decide(&second, &url, &digest, "approve").await;
    assert_eq!(done.status(), StatusCode::OK);
    assert_eq!(settings::undecided(&f.state).await.unwrap().unwrap(), 0);
    let (two_people, actor): (bool, String) = sqlx::query_as(
        "SELECT two_people, actor FROM console_sign_in_changes WHERE environment_id = $1",
    )
    .bind(&fleet)
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(two_people);
    assert_eq!(actor, "proposer and reviewer");
}

/// A replica without the name has been silent for so long that the others put
/// the settings in force without it. It serves, loses nothing it may do, and
/// still gives nobody more than two people approved.
#[tokio::test]
async fn two_person_sign_in_holds_on_a_replica_that_was_out_of_contact() {
    let Some((_db, r)) = Replicas::listed("").await else {
        return;
    };
    let nameless = r.nameless().await;
    let newcomer = "  - {match: {subject: newcomer}, tenant: sign-in, server: mgmt}\n";
    let silent = std::time::Duration::from_secs(601);
    nameless.fleet.age_contact(silent);
    r.expire(&nameless, 601).await;
    r.write(newcomer);
    assert_eq!(r.visit_on(&nameless, "newcomer").await, StatusCode::OK);
    r.write("");
    r.approve().await;
    r.write(newcomer);
    for returned in [false, true] {
        if returned {
            crate::replica_fleet::beat(&nameless).await.unwrap();
        }
        assert!(!nameless.fleet.in_contact());
        let status = r.visit_on(&nameless, "newcomer").await;
        assert_eq!(status, StatusCode::FORBIDDEN, "returned: {returned}");
        assert_eq!(r.visit_on(&nameless, "manager").await, StatusCode::OK);
    }
    // While it cannot read the approved settings, nobody signs in there.
    nameless.pg_pool().unwrap().close().await;
    let status = r.visit_on(&nameless, "manager").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
}

#[tokio::test]
async fn two_person_sign_in_additions_wait_and_removals_do_not() {
    let both = "  - {match: {subject: observer}, tenant: sign-in, server: auditor}\n";
    let Some((_db, r)) = Replicas::in_force(both).await else {
        return;
    };
    let (open, closed) = ([StatusCode::OK; 2], [StatusCode::FORBIDDEN; 2]);
    assert_eq!(r.visit("observer", "/admin/audit").await, open);
    // An addition and a wider role wait on both replicas.
    let wider = both.replace(
        "observer}, tenant: sign-in, server: auditor",
        "observer}, tenant: sign-in, server: mgmt",
    ) + "  - {match: {subject: newcomer}, tenant: sign-in, server: mgmt}\n";
    r.write(&wider);
    assert_eq!(r.visit("newcomer", PAGE).await, closed);
    assert_eq!(r.visit("observer", "/admin/audit").await, open);
    assert_eq!(r.visit("observer", "/admin/tokens").await, closed);
    // A lost permission and a removed rule work at the next request, also
    // for a session that is open.
    let session = r.f.login("observer", "staff-9").await;
    let page = |path: &'static str| {
        let (state, session) = (&r.other, &session);
        async move {
            proxy_request(
                state,
                path,
                Some(&session.token),
                Some(&session.handle),
                None,
            )
            .await
            .status()
        }
    };
    assert_eq!(page("/admin/audit").await, StatusCode::OK);
    r.write(&both.replace(
        "observer}, tenant: sign-in, server: auditor",
        "observer}, tenant: sign-in, server: reader",
    ));
    assert_eq!(page("/admin/audit").await, StatusCode::FORBIDDEN);
    assert_eq!(page(PAGE).await, StatusCode::OK);
    r.write(&both.replace("subject: observer", "subject: someone"));
    assert_eq!(page(PAGE).await, StatusCode::FORBIDDEN);
    assert_eq!(r.visit("observer", PAGE).await, closed);
    // Put back exactly as approved, it works again.
    r.write(both);
    assert_eq!(r.visit("observer", PAGE).await, open);
    // A file without the name does not end the requirement of a running
    // replica, and a file without rules lets nobody in.
    let nameless = rules(&r.f.tenant, &wider).replace(&format!("approvals: [{KEY}]"), "");
    std::fs::write(&r.f.path, nameless).unwrap();
    assert_eq!(r.visit("newcomer", PAGE).await, closed);
    std::fs::write(&r.f.path, "version: 1\noperators: []\n").unwrap();
    assert_eq!(r.visit("observer", PAGE).await, closed);
    // Once the shorter content is approved, the old rule waits again. One
    // replica is missing meanwhile: only the beginning needs all of them.
    r.write("");
    sqlx::query("DELETE FROM server_replica_heartbeats WHERE replica_id = $1")
        .bind(&r.other.fleet.replica_id)
        .execute(r.f.state.pg_pool().unwrap())
        .await
        .unwrap();
    r.decide_as(&[&r.f.state]).await;
    r.write(both);
    assert_eq!(r.visit("observer", PAGE).await, closed);

    // After the decision both replicas use the new content.
    r.write(&wider);
    assert_eq!(settings::undecided(&r.f.state).await.unwrap().unwrap(), 1);
    r.approve().await;
    assert_eq!(r.visit("newcomer", PAGE).await, open);
    assert_eq!(r.visit("observer", "/admin/tokens").await, open);
    assert_eq!(settings::undecided(&r.f.state).await.unwrap().unwrap(), 0);

    // The database cannot be read, so nobody signs in on the file alone.
    r.other.pg_pool().unwrap().close().await;
    let [_, status] = r.visit("newcomer", PAGE).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
}

#[tokio::test]
async fn two_person_sign_in_refuses_a_wider_start_and_offers_it() {
    let Some((_db, r)) = Replicas::in_force("").await else {
        return;
    };
    let f = &r.f;
    let fleet = f.state.fleet.environment();
    let live = || async {
        let known = crate::replica_fleet::known(&f.state).await.unwrap();
        assert!(known.unconfirmed.is_empty());
        known.live.len()
    };
    let with = |tokens: &[(&str, StaticRole)]| {
        let mut config = r.config.clone();
        config.auth = AuthMode::Static(
            tokens
                .iter()
                .map(|(token, role)| ((*token).into(), f.tenant.clone(), *role))
                .collect(),
        );
        config
    };
    // Narrower settings and other API credentials start at once.
    let readers = with(&[("m", StaticRole::Mgmt), ("new-reader", StaticRole::Ro)]);
    drop(r.restart(&readers, true, &fleet).await.unwrap());
    drop(r.restart(&r.config, false, &fleet).await.unwrap());
    let before = live().await;

    let wider = with(&[("m", StaticRole::Mgmt), ("second", StaticRole::Mgmt)]);
    let message = r
        .restart(&wider, true, &fleet)
        .await
        .err()
        .unwrap()
        .to_string();
    assert!(message.contains("another management token"), "{message}");
    assert!(!message.contains("second"), "{message}");
    assert_eq!(
        live().await,
        before,
        "a refused start is not a live replica"
    );
    // Another environment of this database is no way around the decision.
    let message = r
        .restart(&r.config, true, "another-environment")
        .await
        .err()
        .unwrap()
        .to_string();
    assert!(
        message.contains("approved for this environment"),
        "{message}"
    );
    // A file without the name, as one person could write it.
    std::fs::write(&f.path, f.rules.replace(&format!("approvals: [{KEY}]"), "")).unwrap();
    let message = r
        .restart(&r.config, true, &fleet)
        .await
        .err()
        .unwrap()
        .to_string();
    assert!(message.contains("approvals does not contain"), "{message}");
    std::fs::write(&f.path, &f.rules).unwrap();

    // The refused settings wait for a decision, and then the start succeeds.
    let (environment, digest): (String, String) = sqlx::query_as(
        "SELECT environment_id, digest FROM console_sign_in_candidates
         WHERE jsonb_array_length(settings->'tokens') = 2",
    )
    .fetch_one(f.state.pg_pool().unwrap())
    .await
    .unwrap();
    assert_eq!(environment, fleet);
    let (first, second) = (
        f.login("proposer", "staff-1").await,
        f.login("reviewer", "staff-2").await,
    );
    let command = json!({"action": KEY, "settings": digest});
    let (url, digest) = f.file(&first, &second, command).await;
    let page = body_string(
        proxy_request(
            &f.state,
            &url,
            Some(&second.token),
            Some(&second.handle),
            None,
        )
        .await,
    )
    .await;
    assert!(
        page.contains("+ management token of tenant sign-in"),
        "{page}"
    );
    let done = f.decide(&second, &url, &digest, "approve").await;
    assert_eq!(done.status(), StatusCode::OK);
    r.restart(&wider, true, &fleet).await.unwrap();
}

#[tokio::test]
async fn two_person_sign_in_one_person_can_end_it_only_offline_and_marked() {
    let Some((_db, r)) = Replicas::in_force("").await else {
        return;
    };
    let f = &r.f;
    let pool = f.state.pg_pool().unwrap();
    let fleet = f.state.fleet.environment();
    let run = |args: &[&str]| {
        let args = args.iter().map(|a| a.to_string()).collect::<Vec<_>>();
        let (config, fleet) = (&r.config, &fleet);
        async move { settings::execute(config, pool, fleet, &args).await }
    };
    for args in [
        &["end"][..],
        &["end", "--actor", "a"],
        &["end", "--actor", " ", "--reason", "r"],
        &["status", "--reason", "r"],
        &["start"],
    ] {
        assert!(run(args).await.is_err(), "{args:?}");
    }
    let newcomer = "  - {match: {subject: newcomer}, tenant: sign-in, server: mgmt}\n";
    r.write(newcomer);
    assert_eq!(r.visit("newcomer", PAGE).await, [StatusCode::FORBIDDEN; 2]);
    let end = ["end", "--actor", "on call", "--reason", "an approver left"];
    let done = run(&end).await.unwrap();
    assert_eq!(
        (&done["result"], &done["two_people"]),
        (&json!("ended"), &json!(false))
    );
    assert_eq!(run(&end).await.unwrap()["result"], "unchanged");
    assert_eq!(r.visit("newcomer", PAGE).await, [StatusCode::OK; 2]);
    // No environment is in force now, so another one can start.
    drop(r.restart(&r.config, true, "second").await.unwrap());
    // The mark stays, also on a start without the name, until the next
    // decision by two people.
    assert_eq!(settings::undecided(&f.state).await.unwrap().unwrap(), 1);
    std::fs::write(&f.path, f.rules.replace(&format!("approvals: [{KEY}]"), "")).unwrap();
    let plain = r.restart(&r.config, true, &fleet).await.unwrap();
    assert_eq!(settings::undecided(&plain).await.unwrap().unwrap(), 1);
    r.write(newcomer);
    let status = run(&["status"]).await.unwrap();
    assert_eq!(status["required"], false);
    assert_eq!(status["changes"][0]["reason"], "an approver left");
    assert_eq!(status["changes"][0]["two_people"], false);
    sqlx::query("DELETE FROM server_replica_heartbeats WHERE replica_id = $1")
        .bind(&plain.fleet.replica_id)
        .execute(pool)
        .await
        .unwrap();
    r.approve().await;
    assert_eq!(settings::undecided(&f.state).await.unwrap().unwrap(), 0);
    assert_eq!(run(&["status"]).await.unwrap()["required"], true);
}
