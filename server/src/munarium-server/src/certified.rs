// SPDX-License-Identifier: Apache-2.0
//! An opt-in review binds one complete answer to its exact evidence. A miss
//! never changes the ordinary answering path or returns a candidate id.
use crate::{
    curation::review::Reviewer,
    state::{request_hash, AppState},
};
use chrono::{DateTime, Utc};
use munarium_access::AccessCtx;
use munarium_api_types as dto;
use munarium_core::{retrieval::CollectionInfo, KernelError, Result};
use munarium_limits::Limit;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{Postgres, Transaction};
use std::collections::BTreeMap;

mod api;
mod evidence;
mod matching;
pub(crate) use api::*;
pub(crate) use evidence::Pins;
use matching::{normalize, RULE};
mod reuse;
pub(crate) use reuse::Reused;

type Tx<'a> = Transaction<'a, Postgres>;

fn storage() -> KernelError {
    KernelError::Storage("certified answer storage unavailable".into())
}
fn database(error: sqlx::Error) -> KernelError {
    if error.as_database_error().is_some_and(|e| {
        e.is_unique_violation() || matches!(e.code().as_deref(), Some("40001" | "55P03" | "40P01"))
    }) {
        return KernelError::HeadConflict {
            expected: 0,
            actual: 1,
        };
    }
    let code = error
        .as_database_error()
        .and_then(|e| e.code())
        .unwrap_or("driver".into());
    tracing::warn!(operation="certified_answer",class=%code,"database operation failed");
    storage()
}
fn missing() -> KernelError {
    KernelError::NotFound {
        kind: "certified answer",
        id: "unavailable".into(),
    }
}
fn invalid(message: &str) -> KernelError {
    KernelError::InvalidInput(message.into())
}

async fn begin(state: &AppState) -> Result<Tx<'static>> {
    let mut tx = crate::runbooks_api::pool(state)?
        .begin()
        .await
        .map_err(database)?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
        .execute(&mut *tx)
        .await
        .map_err(database)?;
    // Owner writes lock evidence and then invalidate the answer by trigger.
    // Give up our inverse lock order before the usual deadlock detector runs.
    sqlx::query("SET LOCAL lock_timeout='250ms'")
        .execute(&mut *tx)
        .await
        .map_err(database)?;
    Ok(tx)
}

#[derive(sqlx::FromRow)]
struct Record {
    id: i64,
    author: String,
    session_id: Option<String>,
    runbook_ref: Option<String>,
    collections: Vec<String>,
    claim_ids: Vec<String>,
    state: String,
    contents: Option<Value>,
    reviewer: Option<String>,
    reviewed_at: Option<DateTime<Utc>>,
    created_at: DateTime<Utc>,
    ended_at: Option<DateTime<Utc>>,
}

#[derive(Serialize, Deserialize)]
struct Contents {
    question: String,
    reply: Value,
    pins: Pins,
    snapshot: Value,
    reason: Option<String>,
    withdrawal: Option<String>,
}

fn canonical_filter(filter: Option<&Value>) -> Value {
    let mut result = filter.cloned().unwrap_or(Value::Null);
    if let Some(obj) = result.as_object_mut() {
        for value in obj.values_mut() {
            if let Some(values) = value.as_array_mut() {
                values.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
                values.dedup();
            }
        }
        return json!(obj.iter().collect::<BTreeMap<_, _>>());
    }
    result
}

/// The collection set is taken before query-dependent routing. Both the
/// namespace and the effective research profile belong to the request.
pub(crate) struct Question {
    key: String,
    question: String,
    pub(crate) collections: BTreeMap<String, String>,
    session: Option<String>,
    runbook: Option<String>,
    application: Option<String>,
}
pub(crate) struct Session<'a> {
    pub id: &'a str,
    pub runbook: &'a str,
    pub profile: Option<&'a str>,
    pub availability: Option<dto::CollectionAvailabilityDto>,
}
async fn application(state: &AppState, tx: &mut Tx<'_>, a: &AccessCtx) -> Result<Option<String>> {
    if a.jti.is_empty() {
        return Ok(None);
    }
    let application:Option<String>=sqlx::query_scalar(
        "SELECT application_id FROM access_tokens WHERE tenant_id=$1 AND jti=$2
        AND uid=$3 AND revoked_at IS NULL AND expires_at>clock_timestamp()
        AND access_level=$4 AND compartments=$5 AND scopes=$6 AND runbook_refs IS NOT DISTINCT FROM $7::text[]
        AND mcp_sets IS NOT DISTINCT FROM $8::text[] FOR SHARE",
    )
    .bind(&a.tenant_id)
    .bind(&a.jti)
    .bind(&a.uid).bind(a.level).bind(&a.compartments).bind(&a.scopes).bind(&a.runbooks).bind(&a.mcp_sets)
    .fetch_optional(&mut **tx)
    .await
    .map_err(database)?
    .ok_or_else(missing)?;
    if application.is_some() != crate::applications::is_application_token(&a.jti) {
        return Err(missing());
    }
    if let Some(id) = &application {
        // A plain snapshot read could miss a change committed after the
        // answer lookup. Lock all authority rows before checking their values.
        sqlx::query(
            "SELECT 1 FROM application_registrations
                    WHERE tenant_id=$1 AND application_id=$2 FOR SHARE",
        )
        .bind(&a.tenant_id)
        .bind(id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(database)?
        .ok_or_else(missing)?;
        if a.jti.starts_with("grant-") {
            sqlx::query("SELECT 1 FROM application_grant_policies WHERE tenant_id=$1 FOR SHARE")
                .bind(&a.tenant_id)
                .fetch_optional(&mut **tx)
                .await
                .map_err(database)?
                .ok_or_else(missing)?;
        }
        crate::applications::check_live_on(state, a, tx).await?;
    }
    Ok(application)
}

impl Question {
    pub(crate) async fn prepare(
        state: &AppState,
        access: &AccessCtx,
        question: &str,
        filter: Option<&Value>,
        members: &[CollectionInfo],
        session: Option<Session<'_>>,
    ) -> Option<Self> {
        let pool = state.pg_pool()?;
        if matches!(state.config.auth, crate::config::AuthMode::Disabled)
            || members.is_empty()
            || access.uid.trim().is_empty()
            || access.uid.trim() != access.uid
            || access.uid.len() > 256
            || access.uid == "anonymous"
        {
            return None;
        }
        let tenant = &access.tenant_id;
        let collections: BTreeMap<_, _> = members
            .iter()
            .map(|c| (c.name.clone(), c.id.clone()))
            .collect();
        let ids: Vec<_> = collections.values().cloned().collect();
        let enabled: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM certified_answer_settings
             WHERE tenant_id=$1 AND collection_id=ANY($2) AND enabled",
        )
        .bind(tenant)
        .bind(&ids)
        .fetch_one(pool)
        .await
        .map_err(database)
        .ok()?;
        if enabled as usize != ids.len() {
            return None;
        }
        if let Some(s) = &session {
            if sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT FROM session_turns WHERE tenant_id=$1 AND session_id=$2)",
            )
            .bind(tenant)
            .bind(s.id)
            .fetch_one(pool)
            .await
            .map_err(database)
            .ok()?
            {
                return None;
            }
        }
        let mut tx = begin(state).await.ok()?;
        let application = application(state, &mut tx, access).await.ok()?;
        tx.commit().await.map_err(database).ok()?;
        let shapes = members
            .iter()
            .map(|c| (&c.id, &c.shape_ref))
            .collect::<BTreeMap<_, _>>();
        let runbook = session.as_ref().map(|s| s.runbook.to_owned());
        let profile = session.as_ref().and_then(|s| s.profile);
        let normalized = normalize(question);
        if normalized.is_empty() {
            return None;
        }
        let key = request_hash(
            &serde_json::to_vec(&(
                RULE,
                tenant,
                &application,
                shapes,
                &runbook,
                profile,
                session.as_ref().and_then(|s| s.availability),
                canonical_filter(filter),
                normalized,
            ))
            .ok()?,
        );
        Some(Self {
            key,
            question: question.to_owned(),
            collections,
            session: session.map(|s| s.id.to_owned()),
            runbook,
            application,
        })
    }

    /// A stored answer with a conflict report serves only callers who ask for
    /// one, and the reverse. Keys without the option keep their value.
    pub(crate) fn comparing(mut self, multi_collection: bool) -> Self {
        if multi_collection {
            self.key = request_hash(format!("{}/multi_collection", self.key).as_bytes());
        }
        self
    }

    fn log_skipped(&self, tenant: &str, limit: Limit) {
        tracing::warn!(
            event.name = crate::logging::CERTIFICATION_SKIPPED,
            tenant_id = tenant,
            session_id = self.session.as_deref().unwrap_or_default(),
            limit = limit.definition().name,
            "certification candidate skipped"
        );
    }

    pub(crate) async fn save(
        &self,
        state: &AppState,
        a: &AccessCtx,
        reply: Value,
        mut pins: Pins,
    ) -> Result<()> {
        if pins.passages.is_empty() && pins.claims.is_empty() {
            return Ok(());
        }
        let mut tx = begin(state).await?;
        // A count and insert under repeatable read can race a second writer
        // using an older snapshot. A serialization failure skips this optional
        // capture and the caller still receives the ordinary answer.
        sqlx::query("SET TRANSACTION ISOLATION LEVEL SERIALIZABLE")
            .execute(&mut *tx)
            .await
            .map_err(database)?;
        if application(state, &mut tx, a).await? != self.application {
            return Ok(());
        }
        let ids: Vec<_> = self.collections.values().cloned().collect();
        let tenant = &a.tenant_id;
        if !pins.resolve_envelopes(&mut tx, tenant, self).await? {
            return Ok(());
        }
        if let Some(session) = &self.session {
            let unchanged:bool=sqlx::query_scalar("SELECT EXISTS (SELECT FROM session_turns WHERE tenant_id=$1
                AND session_id=$2 AND ordinal=1 AND uid=$3 AND query=$4 AND hits=$5 AND envelope=$6
                AND completion->>'text'=$7 AND completion->'statement_support' IS NOT DISTINCT FROM $8::jsonb
                AND completion->'multi_collection' IS NOT DISTINCT FROM $9::jsonb FOR SHARE)")
                .bind(tenant).bind(session).bind(&a.uid).bind(&self.question)
                .bind(&reply["hits"]).bind(&reply["envelopes"]).bind(reply["completion"]["text"].as_str())
                .bind(reply["completion"].get("statement_support")).bind(reply["completion"].get("multi_collection"))
                .fetch_one(&mut *tx).await.map_err(database)?;
            if !unchanged {
                return Ok(());
            }
        }
        let mut record = Record {
            id: 0,
            author: a.uid.clone(),
            session_id: self.session.clone(),
            runbook_ref: self.runbook.clone(),
            collections: ids,
            claim_ids: pins.claims.iter().map(|c| c.id.clone()).collect(),
            state: "candidate".into(),
            contents: None,
            reviewer: None,
            reviewed_at: None,
            created_at: Utc::now(),
            ended_at: None,
        };
        for p in &pins.passages {
            if !record.collections.contains(&p.collection_id) {
                record.collections.push(p.collection_id.clone())
            }
        }
        if !record.visible(&mut tx, a).await? {
            return Ok(());
        }
        let Some(snapshot) = record.snapshot(&mut tx, state, tenant, &pins).await? else {
            return Ok(());
        };
        let sources = pins
            .passages
            .iter()
            .map(|p| p.source_id.clone())
            .collect::<Vec<_>>();
        let contents = serde_json::to_value(Contents {
            question: self.question.clone(),
            reply,
            pins,
            snapshot,
            reason: None,
            withdrawal: None,
        })
        .map_err(|_| storage())?;
        if !Limit::CertifiedBytes.accepts(contents.to_string().len() as u64) {
            self.log_skipped(tenant, Limit::CertifiedBytes);
            return Ok(());
        }
        let inserted = sqlx::query("INSERT INTO certified_answers(tenant_id,author,session_id,runbook_ref,collections,source_ids,claim_ids,rule,match_key,contents)
            SELECT $1,$2,$3,$4,$5,$6,$7,$8,$9,$10
            WHERE (SELECT count(*) FROM certified_answers WHERE tenant_id=$1 AND contents IS NOT NULL)<$11")
            .bind(tenant).bind(&a.uid).bind(&self.session).bind(&self.runbook)
            .bind(&record.collections).bind(sources).bind(&record.claim_ids).bind(RULE).bind(&self.key)
            .bind(contents).bind(state.curation.certified_max_records as i64)
            .execute(&mut *tx).await.map_err(database)?;
        tx.commit().await.map_err(database)?;
        if inserted.rows_affected() == 0 {
            self.log_skipped(tenant, Limit::CertifiedRecords);
        }
        Ok(())
    }
}

/// Report reads can include the approved answer and every quoted passage.
/// Retirement erases the review copy, not the transcript. Recheck the
/// retained access metadata independently of the review state and contents.
pub(crate) async fn check_transcript(state: &AppState, a: &AccessCtx, ids: &[i64]) -> Result<()> {
    let mut tx = begin(state).await?;
    let rows = sqlx::query_as::<_, Record>(
        "SELECT id,author,session_id,runbook_ref,collections,claim_ids,
          state,NULL::jsonb AS contents,reviewer,reviewed_at,created_at,ended_at
          FROM certified_answers WHERE tenant_id=$1 AND id=ANY($2)",
    )
    .bind(&a.tenant_id)
    .bind(ids)
    .fetch_all(&mut *tx)
    .await
    .map_err(database)?;
    if rows.len() != ids.len() {
        return Err(crate::multi_collection::denied());
    }
    for row in rows {
        if !row.visible(&mut tx, a).await? {
            return Err(crate::multi_collection::denied());
        }
    }
    tx.commit().await.map_err(database)
}
