// SPDX-License-Identifier: Apache-2.0
//! Console sessions of this process. There is one replica and no fleet, and
//! direct sign-in needs PostgreSQL.

use async_trait::async_trait;
use chrono::{DateTime, Duration, Utc};
use munarium_core::console_sessions::*;
use munarium_core::{KernelError, Result};
use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Mutex, MutexGuard};

#[derive(Debug)]
struct Session {
    record: SessionRecord,
    credential_digest: String,
    binding_secret: String,
}

#[derive(Debug)]
struct Watermark {
    challenge: Reentry,
    required: bool,
}

#[derive(Debug, Default)]
struct Sessions {
    sessions: HashMap<String, Session>,
    watermarks: HashMap<(String, String, String), Watermark>,
}

#[derive(Debug, Default)]
pub struct MemConsoleSessions {
    mem: Mutex<Sessions>,
    /// Seconds added to the process clock. Always zero outside tests.
    skew_secs: AtomicI64,
}

fn key(identity: Identity<'_>) -> (String, String, String) {
    (
        identity.tenant.to_owned(),
        identity.issuer.to_owned(),
        identity.subject.to_owned(),
    )
}

impl Sessions {
    fn watermark(&mut self, identity: Identity<'_>) -> &mut Watermark {
        // A restart forgets every explicit end. Require a new authorization
        // whenever a handle cannot be resolved, even for the first session.
        self.watermarks
            .entry(key(identity))
            .or_insert_with(|| Watermark {
                challenge: Reentry {
                    end: None,
                    nonce: new_reentry_nonce(),
                },
                required: true,
            })
    }
}

impl MemConsoleSessions {
    fn now(&self) -> DateTime<Utc> {
        Utc::now() + Duration::seconds(self.skew_secs.load(Ordering::Relaxed))
    }

    /// Move the clock of this store. Only for tests.
    pub fn advance_clock(&self, secs: i64) {
        self.skew_secs.fetch_add(secs, Ordering::Relaxed);
    }

    fn lock(&self) -> MutexGuard<'_, Sessions> {
        self.mem.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn shown(&self, session: &Session, limits: Limits) -> SessionRecord {
        SessionRecord {
            live: session.record.live_at(self.now(), limits),
            ..session.record.clone()
        }
    }
}

#[async_trait]
impl ConsoleSessionStore for MemConsoleSessions {
    async fn reentry(&self, identity: Identity<'_>) -> Result<Option<Reentry>> {
        let mut mem = self.lock();
        let watermark = mem.watermark(identity);
        Ok(watermark.required.then(|| watermark.challenge.clone()))
    }

    async fn create(&self, new: NewSession, limits: Limits, entry: Entry<'_>) -> Result<Created> {
        if new.mapping_inputs.is_some() {
            return Ok(Created::Unavailable);
        }
        let now = self.now();
        let mut mem = self.lock();
        if let (Entry::Forwarded { nonce }, Some(issuer), Some(subject)) =
            (entry, &new.issuer, &new.subject)
        {
            let watermark = mem.watermark(Identity {
                tenant: &new.tenant_id,
                issuer,
                subject,
            });
            if watermark.required {
                if !watermark.challenge.matches(nonce) {
                    return Ok(Created::Blocked(Some(watermark.challenge.clone())));
                }
                *watermark = Watermark {
                    challenge: Reentry {
                        end: None,
                        nonce: new_reentry_nonce(),
                    },
                    required: false,
                };
            } else if nonce.is_some_and(is_reentry_nonce) {
                return Ok(Created::Blocked(None));
            }
        }
        mem.sessions
            .retain(|_, s| s.record.expires_at + Duration::days(PRUNE_AFTER_DAYS) >= now);
        mem.sessions.insert(
            new.handle_digest,
            Session {
                record: SessionRecord {
                    session_id: new.session_id,
                    tenant_id: new.tenant_id,
                    role: new.role,
                    auth_kind: new.auth_kind.to_owned(),
                    issuer: new.issuer,
                    subject: new.subject,
                    display_name: new.display_name,
                    created_by: new.created_by,
                    created_at: now,
                    last_seen_at: now,
                    idle_secs: limits.idle,
                    expires_at: now + Duration::seconds(limits.max),
                    revoked_at: None,
                    revoked_reason: None,
                    live: true,
                    superseded: false,
                },
                credential_digest: new.credential_digest,
                binding_secret: new.binding_secret,
            },
        );
        Ok(Created::Yes)
    }

    async fn mapping_inputs(&self, _handle_digest: &str) -> Result<Option<serde_json::Value>> {
        Err(KernelError::Storage(
            "direct sign-in requires the postgres store".into(),
        ))
    }

    async fn resolve(
        &self,
        handle_digest: &str,
        bearer: Bearer<'_>,
        limits: Limits,
        touch: bool,
    ) -> Result<Option<Found>> {
        let now = self.now();
        let mut mem = self.lock();
        let Some(session) = mem
            .sessions
            .get_mut(handle_digest)
            .filter(|s| s.record.live_at(now, limits))
        else {
            return Ok(None);
        };
        let record = &mut session.record;
        let known = |role: &str| matches!(role, "view" | "mgmt");
        let (matches, present) = match bearer {
            Bearer::Token => (record.auth_kind == "token", None),
            Bearer::Operator {
                identity,
                role,
                direct,
            } => (
                !direct
                    && record.auth_kind == "proxy"
                    && record.tenant_id == identity.tenant
                    && known(&record.role)
                    && known(role)
                    && record.issuer.as_deref() == Some(identity.issuer)
                    && record.subject.as_deref() == Some(identity.subject),
                Some(role),
            ),
        };
        if !matches {
            return Ok(None);
        }
        if touch {
            record.last_seen_at = now;
            if let Some(role) = present {
                record.role = role.to_owned();
            }
        }
        Ok(Some(Found {
            session_id: record.session_id.clone(),
            tenant_id: record.tenant_id.clone(),
            role: record.role.clone(),
            credential_digest: session.credential_digest.clone(),
            binding_secret: session.binding_secret.clone(),
            bootstrap: false,
        }))
    }

    async fn end(&self, target: Target<'_>, end: SessionEnd) -> Result<Option<String>> {
        let now = self.now();
        let mut mem = self.lock();
        let session = match target {
            Target::Session { tenant, id } => mem
                .sessions
                .values_mut()
                .find(|s| s.record.tenant_id == tenant && s.record.session_id == id),
            Target::Handle { digest } => mem.sessions.get_mut(digest),
        };
        let Some(record) = session
            .map(|s| &mut s.record)
            .filter(|r| r.revoked_at.is_none())
        else {
            return Ok(None);
        };
        record.revoked_at = Some(now);
        record.revoked_reason = Some(end.reason().into());
        let nonce = new_reentry_nonce();
        if let (Some(issuer), Some(subject)) = (&record.issuer, &record.subject) {
            let key = (record.tenant_id.clone(), issuer.clone(), subject.clone());
            mem.watermarks.insert(
                key,
                Watermark {
                    challenge: Reentry {
                        end: Some(end),
                        nonce: nonce.clone(),
                    },
                    required: true,
                },
            );
        }
        Ok(Some(nonce))
    }

    async fn list(&self, tenant: &str, limits: Limits, limit: i64) -> Result<Vec<SessionRecord>> {
        let mut out: Vec<_> = self
            .lock()
            .sessions
            .values()
            .filter(|s| s.record.tenant_id == tenant)
            .map(|s| self.shown(s, limits))
            .collect();
        out.sort_by(|a, b| (b.created_at, &b.session_id).cmp(&(a.created_at, &a.session_id)));
        out.truncate(usize::try_from(limit).unwrap_or(0));
        Ok(out)
    }

    async fn get(
        &self,
        tenant: &str,
        session_id: &str,
        limits: Limits,
    ) -> Result<Option<SessionRecord>> {
        Ok(self
            .lock()
            .sessions
            .values()
            .find(|s| s.record.tenant_id == tenant && s.record.session_id == session_id)
            .map(|s| self.shown(s, limits)))
    }
}
