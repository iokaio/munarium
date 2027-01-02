// SPDX-License-Identifier: Apache-2.0
//! The caller and content stay with the admitting Server. No Open until
//! the fence commit has been acknowledged. A sealed run never requeues.
use super::*;
use munarium_compute_wire::{self as wire, v2};
use munarium_core::sources::SourceKey;
use tokio::sync::mpsc;

struct Waiting<'a> {
    registry: &'a Registry,
    invocation: &'a str,
}
impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        if let Ok(mut pending) = self.registry.waiters.lock() {
            pending.remove(self.invocation);
        }
        self.registry.demand.send_replace(());
    }
}

pub(super) struct Cleanup {
    claim: queue::Claim,
    stream: oneshot::Receiver<()>,
    pool: sqlx::PgPool,
    end: Instant,
}

impl Cleanup {
    // Subscribe before Bind but apply the notification only after completion.
    // The original Control stream reserves a separate confirmation for
    // every ticket and generation, even when Done arrives much later.
    pub(super) fn confirm(self) {
        tokio::spawn(async move {
            if let Ok(Ok(())) = timeout_at(self.end, self.stream).await {
                let _ = self.claim.cleaned(&self.pool).await;
            }
        });
    }
}

fn busy(reason: &str) -> Value {
    let mut result = custom_problem(CustomError::overloaded());
    result["detail"] = format!("Code Mode {reason}. Nothing ran. Retry in one second.").into();
    result
}

fn enqueued(status: queue::Enqueue) -> Result<(), Value> {
    use queue::Enqueue::*;
    Err(match status {
        Waiting => return Ok(()),
        QueueFull => busy("queue length reached"),
        TenantFull => busy("tenant share reached"),
        TokenFull => busy("token run limit reached"),
        Expired => busy("queue wait expired"),
        Disabled | Stale => problem::unavailable(),
    })
}

impl Run {
    pub(super) async fn queued(
        &mut self,
        reg: Arc<Registry>,
        artifact: &EvidenceArtifact,
        profile: &str,
        output: usize,
    ) -> Reply {
        let r = &self.request;
        let invocation = &r.admission.invocation_id;
        let m = &artifact.manifest;
        let duration = if profile == wire::LARGE { 45 } else { 15 };
        let wait = queue_wait(&r.state, duration, self.wait_ms);
        // A short caller deadline still permits a prompt start. The same
        // absolute deadline bounds staging, admission and execution.
        let end = if wait.is_zero() {
            r.work_deadline()
        } else {
            r.started + wait
        };
        let remaining = end.saturating_duration_since(Instant::now()).as_millis();
        if remaining == 0 {
            return Err(busy("queue wait expired"));
        }
        let key = SourceKey::new(
            &r.admission.tenant_id,
            &artifact.blob_path,
            m.artifact_hash
                .strip_prefix("sha256:")
                .ok_or_else(|| problem::mismatch(false))?,
        )
        .map_err(|_| storage())?;
        enqueued(
            reg.owner
                .enqueue(
                    &reg.pool,
                    invocation,
                    profile,
                    m.bytes_len,
                    false,
                    remaining.min(i32::MAX as u128) as i32,
                )
                .await
                .map_err(|_| storage())?,
        )?;
        let prepared = staging::prepare(StageInput {
            state: &r.state,
            key: key.clone(),
            bytes: m.bytes_len as u64,
            deadline: end,
        })
        .await
        .map_err(worker::read_problem)?;
        let (tx, mut rx) = mpsc::channel(1);
        let waiting = Waiting {
            registry: &reg,
            invocation,
        };
        {
            let mut pending = reg.waiters.lock().map_err(|_| storage())?;
            if !r.state.mcp.queue.get().is_some_and(|q| {
                q.borrow()
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, &reg))
            }) {
                return Err(problem::unavailable());
            }
            pending.insert(
                invocation.clone(),
                links::Waiter {
                    tx,
                    large_since: (profile == wire::LARGE).then_some(r.started),
                },
            );
        }
        if !reg
            .owner
            .source_ready(&reg.pool, invocation)
            .await
            .map_err(|_| storage())?
        {
            return Err(if Instant::now() >= end {
                busy("queue wait expired")
            } else {
                problem::unavailable()
            });
        }
        reg.demand.send_replace(());
        let mut misses = 0u32;
        let mut open = r.worker_open(artifact, profile, self.source.as_bytes(), output)?;
        open.protocol_version = wire::queue::PROTOCOL_VERSION;
        loop {
            let grant = timeout_at(end, rx.recv())
                .await
                .map_err(|_| {
                    if wait.is_zero() {
                        return problem::timeout();
                    }
                    match reg.sessions.lock() {
                        Ok(links) if !links.is_empty() => {
                            if profile == wire::LARGE && links.values().all(|worker| !worker.large)
                            {
                                problem::worker_without_large()
                            } else {
                                busy("queue wait expired")
                            }
                        }
                        _ => problem::unavailable(),
                    }
                })?
                .ok_or_else(problem::unavailable)?;
            let (claim, permit, channel, hello, welcome, pull, members, expires, stream) =
                grant.receive().ok_or_else(problem::unavailable)?;
            let bind = v2::Bind {
                worker: pull.worker.clone(),
                ticket: pull.ticket,
                owner: hello.owner.clone(),
                nonce: hello.nonce.clone(),
                generation: claim.generation as u64,
                profile: profile.to_owned(),
                program_bytes: open.program_bytes,
                table_bytes: open.table_bytes,
            };
            bind.validate(&hello, &members, &pull)
                .map_err(|_| problem::unavailable())?;
            let transfer = timeout_at(
                end.min(expires),
                worker::Transfer::bind(channel, &bind, permit),
            )
            .await
            .ok()
            .flatten();
            let mut admitted = None;
            if let Some(transfer) = transfer {
                // Once bound, waiting for a request connection can lose the
                // claim. Keep the whole authorization and seal on one backend.
                // Bind consumed the offer. Ready now sets the worker deadline.
                let until = transfer.until;
                let mut committing = false;
                let seal = async {
                    let mut client = crate::mcp_compute::registry::QueueClient::acquire(&reg.seals)
                        .await
                        .map_err(|_| storage())?;
                    let mut db = sqlx::Connection::begin(&mut *client.db)
                        .await
                        .map_err(|_| storage())?;
                    queue::LockedRun::lock(&mut db, reg.owner, invocation)
                        .await
                        .map_err(|_| storage())?;
                    let locked = evidence::lock_for_compute(&mut db, &r.admission.tenant_id, &r.id)
                        .await
                        .map_err(|_| storage())?;
                    self.release(&mut db, locked.as_ref()).await?;
                    if !locked
                        .as_ref()
                        .is_some_and(|e| e.blob_path == artifact.blob_path)
                    {
                        return Err(problem::mismatch(false));
                    }
                    let now = Instant::now();
                    let ready = transfer.until.saturating_duration_since(now).as_millis() as i32;
                    if now < end
                        && ready > 200
                        && claim
                            .seal(&mut db, ready)
                            .await
                            .map_err(|_| storage())?
                            .is_some()
                    {
                        // Even a lost COMMIT reply is terminal. Only the reaper
                        // may decide what happened to an uncertain fence.
                        committing = true;
                        db.commit().await.map_err(|_| storage())?;
                        client.finished = true;
                        return Ok(Some(now));
                    }
                    db.rollback().await.map_err(|_| storage())?;
                    client.finished = true;
                    Ok::<_, Value>(None)
                };
                match timeout_at(until, seal).await {
                    Ok(result) => admitted = result?.map(|now| (transfer, now)),
                    Err(_) if committing => return Err(storage()),
                    // No COMMIT was sent. Close the transaction and give
                    // the claim back just as for a late Bind.
                    Err(_) => {}
                }
            }
            if let Some((transfer, start)) = admitted {
                drop(waiting);
                let run_end = start + Duration::from_secs(duration);
                self.cleanup = Some(Cleanup {
                    claim,
                    stream,
                    pool: reg.pool.clone(),
                    end: run_end + Duration::from_secs(2),
                });
                if Instant::now() >= transfer.until {
                    return Err(problem::unavailable());
                }
                let finish = (run_end - RESERVE).min(r.work_deadline());
                open.deadline_ms =
                    finish.saturating_duration_since(Instant::now()).as_millis() as u64;
                wire::queue::validate_open(&bind, &open)
                    .map_err(|e| problem::worker(&e, profile))?;
                return timeout_at(
                    finish,
                    transfer.execute(
                        &welcome,
                        worker::Execution {
                            request: r,
                            artifact,
                            open,
                            source: self.source.as_bytes(),
                            key,
                            prepared,
                            progress: &mut self.progress,
                        },
                    ),
                )
                .await
                .map_err(|_| problem::timeout())?;
            }
            // The pre-fence Transfer is already closed. PostgreSQL retains
            // the fair round and applies a bounded exponential delay.
            if crate::mcp_compute::registry::give_back(&reg.seals, &claim)
                .await
                .map_err(|_| storage())?
            {
                let backoff = Duration::from_millis(250 << misses.min(3));
                misses = misses.saturating_add(1);
                tokio::time::sleep_until((Instant::now() + backoff).min(end)).await;
                reg.demand.send_replace(());
            }
        }
    }
}
