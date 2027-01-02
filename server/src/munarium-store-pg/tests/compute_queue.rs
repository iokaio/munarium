// SPDX-License-Identifier: Apache-2.0
//! Real PostgreSQL, separate database so concurrent clients see committed rows.
use munarium_store_pg::compute::{
    queue::{mark_dead, reap, recover, Admission, Enqueue, LockedRun, Owner, Reservation, Ticket},
    Completion,
};
use sqlx::{postgres::PgConnectOptions, PgPool};
use uuid::Uuid;

#[tokio::test]
async fn compute_queue_v2() {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        eprintln!("skipping compute queue tests without MUNARIUM_TEST_DATABASE_URL");
        return;
    };
    let admin = PgPool::connect(&url).await.unwrap();
    let name = format!("queue_{}", Uuid::new_v4().simple());
    let options = url.parse::<PgConnectOptions>().unwrap().database(&name);
    sqlx::query(&format!("CREATE DATABASE {name}"))
        .execute(&admin)
        .await
        .unwrap();
    let result = tokio::task::LocalSet::new()
        .run_until(async { tokio::task::spawn_local(exercise(options)).await })
        .await;
    sqlx::query(&format!("DROP DATABASE {name} WITH (FORCE)"))
        .execute(&admin)
        .await
        .unwrap();
    result.unwrap().unwrap();
}

async fn prepare(
    db: &PgPool,
    owner: Owner,
    tenant: &str,
    token: &str,
    id: &str,
) -> sqlx::Result<()> {
    let mut tx = db.begin().await?;
    sqlx::query(
        "INSERT INTO mcp_invocations
        (invocation_id,tenant_id,uid,token_jti,request_id,tool,protocol_version,form,instance_id)
        VALUES ($1,$2,'user',$3,'r','compute_evidence','v2','compute_run','instance')",
    )
    .bind(id)
    .bind(tenant)
    .bind(token)
    .execute(&mut *tx)
    .await?;
    owner
        .prepare(
            &mut tx,
            Admission {
                invocation: id,
                evidence: "e",
                artifact_hash: "a",
                program_sha256: "p",
                program_bytes: 128,
                remaining_ms: 30000,
            },
        )
        .await?;
    tx.commit().await
}

async fn exercise(options: PgConnectOptions) -> sqlx::Result<()> {
    let db = PgPool::connect_with(options).await?;
    sqlx::migrate!("./migrations").run(&db).await.unwrap();
    let queue = sqlx::query_scalar(
        "INSERT INTO cq_queue(environment_id,queue_name)
        VALUES ('test','default') RETURNING queue_id",
    )
    .fetch_one(&db)
    .await?;
    let a = Owner {
        queue,
        epoch: 1,
        boot: Uuid::new_v4(),
    };
    let b = Owner {
        boot: Uuid::new_v4(),
        ..a
    };
    let members = [a.boot, b.boot];
    let worker = Uuid::new_v4();
    let profiles = ["standard".to_owned(), "large".to_owned()];
    let mut ticket = Ticket {
        worker,
        number: 1,
        connected: &members,
        fits: &profiles,
    };
    sqlx::query("INSERT INTO cq_gate(queue_id,max_waiting,tenant_max) VALUES ($1,3,2)")
        .bind(queue)
        .execute(&db)
        .await?;
    for boot in members {
        sqlx::query("INSERT INTO cq_owner(queue_id,owner,alive_until) VALUES ($1,$2,now())")
            .bind(queue)
            .bind(boot)
            .execute(&db)
            .await?;
    }
    assert!(a.heartbeat(&db).await?);
    assert!(!mark_dead(&db, queue, a.boot).await?);
    sqlx::query(
        "INSERT INTO cq_worker(queue_id,worker,alive_until,large_capable)
        VALUES ($1,$2,now()+interval '1 hour',true)",
    )
    .bind(queue)
    .bind(worker)
    .execute(&db)
    .await?;
    prepare(&db, a, "first", "same", "a").await?;
    let enqueue =
        |owner: Owner, id: &'static str| owner.enqueue(&db, id, "standard", 64, true, 30000);
    assert_eq!(enqueue(a, "a").await?, Enqueue::Disabled);
    sqlx::query("UPDATE cq_gate SET enabled=true")
        .execute(&db)
        .await?;
    assert_eq!(
        enqueue(Owner { epoch: 2, ..a }, "a").await?,
        Enqueue::Disabled
    );
    assert_eq!(enqueue(b, "a").await?, Enqueue::Stale);
    assert_eq!(
        a.enqueue(&db, "a", "standard", 64, false, 30000).await?,
        Enqueue::Waiting
    );
    assert_eq!(a.reserve(&db, &ticket, 2).await?, Reservation::Empty);
    ticket.number += 1;
    assert!(!b.source_ready(&db, "a").await?);
    assert!(a.source_ready(&db, "a").await?);
    prepare(&db, a, "first", "same", "duplicate").await?;
    assert_eq!(enqueue(a, "duplicate").await?, Enqueue::TokenFull);
    prepare(&db, a, "first", "second", "b").await?;
    prepare(&db, a, "first", "third", "c").await?;
    let (left, right) = tokio::join!(enqueue(a, "b"), enqueue(a, "c"));
    let results = [left?, right?];
    assert!(results.contains(&Enqueue::Waiting) && results.contains(&Enqueue::TenantFull));
    prepare(&db, b, "second", "same", "large").await?;
    assert_eq!(
        b.enqueue(&db, "large", "large", 1, true, 30000).await?,
        Enqueue::Waiting
    );
    prepare(&db, b, "third", "same", "full").await?;
    assert_eq!(enqueue(b, "full").await?, Enqueue::QueueFull);

    let (one, two) = tokio::join!(a.reserve(&db, &ticket, 2), b.reserve(&db, &ticket, 2));
    let claims = [one?, two?];
    assert!(
        claims.contains(&Reservation::Reserved(a.boot)) && claims.contains(&Reservation::Stale)
    );
    assert!(b.claim(&db, &ticket).await?.is_none());
    let first = a.claim(&db, &ticket).await?.unwrap();
    ticket.number += 1;
    assert_eq!(b.reserve(&db, &ticket, 1).await?, Reservation::Limited);
    assert_eq!(first.invocation, "a");
    assert!(!first.give_back(&db, false).await?);
    assert!(first.give_back(&db, true).await?);
    assert_eq!(a.reserve(&db, &ticket, 2).await?, Reservation::Stale);
    sqlx::query("UPDATE cq_run SET eligible_at=now() WHERE invocation_id='a'")
        .execute(&db)
        .await?;
    assert!(b.claim(&db, &ticket).await?.is_none());
    sqlx::query(
        "UPDATE cq_run SET queued_at=now()-interval '2 seconds' WHERE invocation_id='large'",
    )
    .execute(&db)
    .await?;
    assert!(a.drain(&db, worker, &members).await?);
    ticket.number += 1;
    ticket.fits = &profiles[..1];
    assert_eq!(
        b.reserve(&db, &ticket, 2).await?,
        Reservation::Reserved(a.boot)
    );
    let next = a.claim(&db, &ticket).await?.unwrap();
    assert_eq!(next.invocation, "a");
    assert!(!first.give_back(&db, true).await?);
    assert!(!reap(&db, queue, "a", first.generation).await?);
    let mut tx = db.begin().await?;
    assert!(first.seal(&mut tx, 750).await?.is_none());
    assert!(next.seal(&mut tx, 200).await?.is_none());
    tx.rollback().await?;
    sqlx::query(
        "UPDATE cq_run SET claim_end=now()-interval '1 second',expire_at=now()
        WHERE invocation_id='a'",
    )
    .execute(&db)
    .await?;
    assert!(!reap(&db, queue, "a", next.generation).await?);
    assert!(next.give_back(&db, false).await?);
    ticket.number += 1;
    ticket.fits = &profiles;
    assert_eq!(
        a.reserve(&db, &ticket, 2).await?,
        Reservation::Reserved(b.boot)
    );
    let large = b.claim(&db, &ticket).await?.unwrap();
    assert_eq!(large.invocation, "large");
    let mut tx = db.begin().await?;
    let _locked = LockedRun::lock(&mut tx, b, "large").await?;
    let end = large.seal(&mut tx, 900).await?.unwrap();
    assert!(
        sqlx::query_scalar::<_, bool>(
            "SELECT $1::timestamptz > clock_timestamp()+interval '43 seconds'"
        )
        .bind(end)
        .fetch_one(&mut *tx)
        .await?
    );
    tx.commit().await?;
    assert_eq!(occupied(&db).await?, 2);
    assert!(mark_dead(&db, queue, b.boot).await?);
    assert!(!b.heartbeat(&db).await?);
    assert!(!large.give_back(&db, true).await?);
    assert!(!reap(&db, queue, "large", large.generation).await?);
    sqlx::query("UPDATE cq_run SET run_end=now(),expire_at=now() WHERE invocation_id='large'")
        .execute(&db)
        .await?;
    let (left, right) = tokio::join!(
        reap(&db, queue, "large", large.generation),
        reap(&db, queue, "large", large.generation)
    );
    assert_ne!(left?, right?);
    assert!(!first.cleaned(&db).await?);
    assert!(sqlx::query_scalar::<_,bool>("SELECT token_place IS NOT NULL AND place IS NULL FROM cq_run WHERE invocation_id='large'").fetch_one(&db).await?);
    // Even after expiry the sealed run owns the token until cleanup.
    prepare(&db, a, "second", "same", "successor").await?;
    assert_eq!(enqueue(a, "successor").await?, Enqueue::TokenFull);
    assert!(large.cleaned(&db).await?);
    assert!(!large.cleaned(&db).await?);
    assert!(reap(&db, queue, "full", 0).await?);
    assert!(!reap(&db, queue, "full", 0).await?);
    let outcomes: Vec<String> =
        sqlx::query_scalar("SELECT outcome FROM mcp_compute_completions ORDER BY invocation_id")
            .fetch_all(&db)
            .await?;
    assert_eq!(outcomes, ["refused", "withheld"]);

    ticket.number += 1;
    sqlx::query("UPDATE cq_run SET eligible_at=now() WHERE invocation_id='a'")
        .execute(&db)
        .await?;
    assert_eq!(
        a.reserve(&db, &ticket, 2).await?,
        Reservation::Reserved(a.boot)
    );
    let last = a.claim(&db, &ticket).await?.unwrap();
    let mut tx = db.begin().await?;
    let _before = LockedRun::lock(&mut tx, a, "a").await?;
    assert!(last.seal(&mut tx, 900).await?.is_some());
    tx.commit().await?;
    let mut tx = db.begin().await?;
    let locked = LockedRun::lock(&mut tx, a, "a").await?;
    let mut completion = Completion {
        invocation: "a",
        tenant: "second",
        evidence: "e",
        artifact_hash: "a",
        program_sha256: "p",
        result_sha256: Some("r"),
        worker: Some("w"),
        fuel: Some(1),
        peak: Some(2),
        rows: Some(3),
        worker_ms: Some(4),
        elapsed_ms: 5,
        outcome: "completed",
        status: 200,
        program: None,
    };
    // Looking up the global invocation key still requires the right tenant.
    assert!(matches!(
        completion.save(&mut tx).await,
        Err(sqlx::Error::RowNotFound)
    ));
    completion.tenant = "first";
    completion.save(&mut tx).await?;
    locked.finish(&mut tx, false).await?;
    tx.commit().await?;
    assert!(!reap(&db, queue, "a", last.generation).await?);
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM mcp_compute_completions
        WHERE invocation_id='a' AND outcome='completed'"
        )
        .fetch_one(&db)
        .await?,
        1
    );
    assert_eq!(occupied(&db).await?, 1);
    // A large request remains at the front while other tenants advance.
    sqlx::query("UPDATE cq_gate SET max_waiting=8,tenant_max=4")
        .execute(&db)
        .await?;
    sqlx::query("UPDATE cq_run SET profile='large' WHERE state='waiting'")
        .execute(&db)
        .await?;
    sqlx::query("UPDATE cq_progress SET highest=20")
        .execute(&db)
        .await?;
    prepare(&db, a, "late", "one", "late1").await?;
    prepare(&db, a, "late", "two", "late2").await?;
    assert_eq!(enqueue(a, "late1").await?, Enqueue::Waiting);
    assert_eq!(enqueue(a, "late2").await?, Enqueue::Waiting);
    let rounds: Vec<i64> =
        sqlx::query_scalar("SELECT fair_round FROM cq_run WHERE tenant_id='late' ORDER BY seq")
            .fetch_all(&db)
            .await?;
    assert_eq!(rounds, [21, 22]);
    // Terminal rows stop contributing to the tenant's round immediately.
    sqlx::query("UPDATE cq_run SET wait_end=now(),expire_at=now() WHERE tenant_id='late'")
        .execute(&db)
        .await?;
    assert_eq!(recover(&db, queue, 1).await?, 1);
    assert_eq!(recover(&db, queue, 1).await?, 1);
    assert_eq!(occupied(&db).await?, 1);
    // A prior terminal outcome must not roll back recovery of its neighbour.
    for id in ["expired1", "expired2"] {
        prepare(&db, a, "batch", id, id).await?;
        assert_eq!(enqueue(a, id).await?, Enqueue::Waiting);
    }
    sqlx::query(
        "UPDATE mcp_invocations SET outcome='refused',outcome_at=now(),outcome_status=503
        WHERE invocation_id='expired1'",
    )
    .execute(&db)
    .await?;
    sqlx::query(
        "INSERT INTO mcp_compute_completions
        (invocation_id,tenant_id,evidence_id,artifact_hash,program_sha256,elapsed_ms,outcome)
        VALUES ('expired1','batch','e','a','p',5,'refused')",
    )
    .execute(&db)
    .await?;
    sqlx::query("UPDATE cq_run SET wait_end=now(),expire_at=now() WHERE tenant_id='batch'")
        .execute(&db)
        .await?;
    assert_eq!(recover(&db, queue, 2).await?, 2);
    assert_eq!(occupied(&db).await?, 1);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM cq_run WHERE tenant_id='batch'")
            .fetch_one(&db)
            .await?,
        0
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM mcp_compute_completions WHERE tenant_id='batch'"
        )
        .fetch_one(&db)
        .await?,
        2
    );

    prepare(&db, a, "late", "one", "late3").await?;
    assert_eq!(enqueue(a, "late3").await?, Enqueue::Waiting);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT fair_round FROM cq_run WHERE invocation_id='late3'")
            .fetch_one(&db)
            .await?,
        21
    );

    // A disconnected but still live owner cannot freeze the reference.
    sqlx::query("UPDATE cq_progress SET advanced_at=now()-interval '2 seconds',full_at=now()-interval '2 seconds'").execute(&db).await?;
    sqlx::query(
        "INSERT INTO cq_owner(queue_id,owner,alive_until) VALUES ($1,$2,now()+interval '1 hour')",
    )
    .bind(queue)
    .bind(Uuid::new_v4())
    .execute(&db)
    .await?;
    ticket.number += 1;
    ticket.fits = &profiles[..1];
    assert_eq!(
        a.reserve(&db, &ticket, 2).await?,
        Reservation::Reserved(a.boot)
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT highest FROM cq_progress")
            .fetch_one(&db)
            .await?,
        21
    );
    assert_eq!(occupied(&db).await?, 2);
    resize(&db).await?;

    // A delayed cleanup for the expired holder cannot release its successor.
    assert!(a.heartbeat(&db).await?);
    assert_eq!(enqueue(a, "successor").await?, Enqueue::Waiting);
    assert!(!large.cleaned(&db).await?);
    let holder: String = sqlx::query_scalar(
        "SELECT invocation_id FROM cq_run WHERE queue_id=$1 AND tenant_id='second'
         AND token_jti='same' AND token_place IS NOT NULL AND place IS NOT NULL",
    )
    .bind(queue)
    .fetch_one(&db)
    .await?;
    assert_eq!(holder, "successor");
    prepare(&db, a, "second", "same", "contender").await?;
    assert_eq!(enqueue(a, "contender").await?, Enqueue::TokenFull);
    occupied(&db).await?;
    db.close().await;
    Ok(())
}

async fn occupied(db: &PgPool) -> sqlx::Result<i64> {
    let (held, linked, matching): (i64, i64, bool) = sqlx::query_as(
        "SELECT count(*) FILTER (WHERE p.occupied),
        count(r.place),bool_and(p.occupied=(r.place IS NOT NULL)) FROM cq_place p
        LEFT JOIN cq_run r USING(queue_id,place)",
    )
    .fetch_one(db)
    .await?;
    assert!(matching);
    assert_eq!(held, linked);
    Ok(held)
}

async fn resize(db: &PgPool) -> sqlx::Result<()> {
    let q: i64 = sqlx::query_scalar(
        "INSERT INTO cq_queue(environment_id,queue_name)
        VALUES ('resize','default') RETURNING queue_id",
    )
    .fetch_one(db)
    .await?;
    let owner = Owner {
        queue: q,
        epoch: 1,
        boot: Uuid::new_v4(),
    };
    sqlx::query(
        "INSERT INTO cq_owner(queue_id,owner,alive_until) VALUES ($1,$2,now()+interval '1 hour')",
    )
    .bind(q)
    .bind(owner.boot)
    .execute(db)
    .await?;
    sqlx::query("INSERT INTO cq_gate(queue_id,enabled,max_waiting,tenant_max,token_max,
        configured_length,configured_tenant,configured_token,per_server,waiting_target,tenant_target,token_target)
        VALUES ($1,true,2,1,1,0,0,0,2,2,1,1)").bind(q).execute(db).await?;
    sqlx::query(
        "INSERT INTO server_replica_heartbeats(environment_id,replica_id,instance_id,version,
        plane,replica_count,expires_at) SELECT 'resize',n::text,'instance','1.7','rest',1,
        now()+interval '1 hour' FROM generate_series(1,2)n",
    )
    .execute(db)
    .await?;
    let size = || {
        sqlx::query_scalar::<_, i32>("SELECT waiting FROM cq_resize_v3($1)")
            .bind(q)
            .fetch_one(db)
    };
    assert_eq!(size().await?, 4);
    for id in ["r1", "r2", "r3", "r4", "r5"] {
        prepare(db, owner, id, id, id).await?;
        if id != "r5" {
            assert_eq!(
                owner.enqueue(db, id, "standard", 64, true, 30000).await?,
                Enqueue::Waiting
            );
        }
    }
    for (minutes, expected) in [(9, 4), (11, 2), (-1, 4)] {
        sqlx::query(
            "UPDATE server_replica_heartbeats SET expires_at=now()-make_interval(mins => $1)
             WHERE environment_id='resize' AND replica_id='2'",
        )
        .bind(minutes)
        .execute(db)
        .await?;
        assert_eq!(size().await?, expected);
    }
    sqlx::query(
        "DELETE FROM server_replica_heartbeats WHERE environment_id='resize' AND replica_id='2'",
    )
    .execute(db)
    .await?;
    assert_eq!(size().await?, 2);
    assert_eq!(
        owner.enqueue(db, "r5", "standard", 64, true, 30000).await?,
        Enqueue::QueueFull
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM cq_place WHERE queue_id=$1 AND occupied"
        )
        .bind(q)
        .fetch_one(db)
        .await?,
        4
    );
    sqlx::query(
        "UPDATE cq_run SET wait_end=now(),expire_at=now() WHERE queue_id=$1 AND state='waiting'",
    )
    .bind(q)
    .execute(db)
    .await?;
    assert_eq!(recover(db, q, 4).await?, 4);
    assert_eq!(size().await?, 2);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM cq_place WHERE queue_id=$1")
            .bind(q)
            .fetch_one(db)
            .await?,
        2
    );
    assert_eq!(
        owner.enqueue(db, "r5", "standard", 64, true, 30000).await?,
        Enqueue::Waiting
    );
    occupied(db).await?;
    Ok(())
}
