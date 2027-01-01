// SPDX-License-Identifier: Apache-2.0
use super::*;
use crate::query_api::CollectionQueryResponse;

pub(crate) enum Reused {
    Query(Box<CollectionQueryResponse>),
    Turn(Box<dto::CoveredTurnResponse>),
}

impl Record {
    // Only a holder of FOR UPDATE can retire stale contents. Two readers
    // trying to upgrade shared locks here would block one another.
    pub(super) async fn checked_for_update(
        &mut self,
        tx: &mut Tx<'_>,
        state: &AppState,
        a: &AccessCtx,
    ) -> Result<Option<Contents>> {
        let had_contents = self.contents.is_some();
        let checked = self.checked(tx, state, a).await?;
        if had_contents && checked.is_none() {
            sqlx::query("UPDATE certified_answers SET contents=NULL,state=CASE WHEN state='withdrawn' THEN state ELSE 'invalid' END
                WHERE tenant_id=$1 AND id=$2").bind(&a.tenant_id).bind(self.id).execute(&mut **tx).await.map_err(database)?;
            if self.state != "withdrawn" {
                self.state = "invalid".into()
            }
        }
        Ok(checked)
    }

    async fn checked(
        &mut self,
        tx: &mut Tx<'_>,
        state: &AppState,
        a: &AccessCtx,
    ) -> Result<Option<Contents>> {
        let Some(value) = self.contents.take() else {
            return Ok(None);
        };
        let contents: Contents = serde_json::from_value(value).map_err(|_| storage())?;
        if self
            .snapshot(tx, state, &a.tenant_id, &contents.pins)
            .await?
            .as_ref()
            != Some(&contents.snapshot)
        {
            return Ok(None);
        }
        Ok(Some(contents))
    }
}

impl Question {
    pub(crate) async fn reuse(&self, state: &AppState, a: &AccessCtx) -> Result<Option<Reused>> {
        let hit = self.try_reuse(state, a).await.ok().flatten();
        // On contention we may have lost the transaction to a change of
        // authority. Recheck before sending the ordinary request to a model.
        if hit.is_none() && self.application.is_some() {
            state.check_revocation(a).await?;
        }
        Ok(hit)
    }

    async fn try_reuse(&self, state: &AppState, a: &AccessCtx) -> Result<Option<Reused>> {
        let mut tx = begin(state).await?;
        let tenant = &a.tenant_id;
        // Row locks alone let new readers join ahead of a waiting withdrawal.
        // Queue on the same key as Record::for_update before locking the row.
        // The row lock still detects an edit since our repeatable-read snapshot.
        // Both queue holders cap idle time at two seconds in case a client
        // disappears. Preserve any shorter limit set by the operator.
        let Some(mut record) = sqlx::query_as::<_, Record>(
            "WITH candidate AS MATERIALIZED (
                SELECT id, pg_advisory_xact_lock_shared(
                    hashtextextended('certified-answer/' || tenant_id || '/' || id, 0)),
                    (SELECT set_config(name, least(nullif(setting::int, 0), 2000)::text, true)
                     FROM pg_settings WHERE name='idle_in_transaction_session_timeout')
                FROM certified_answers
                WHERE tenant_id=$1 AND match_key=$2 AND rule=$3 AND state='certified'
            )
            SELECT a.* FROM certified_answers a JOIN candidate USING (id)
            WHERE a.tenant_id=$1 FOR SHARE OF a",
        )
        .bind(tenant)
        .bind(&self.key)
        .bind(RULE)
        .fetch_optional(&mut *tx)
        .await
        .map_err(database)?
        else {
            return Ok(None);
        };
        if !record.visible(&mut tx, a).await?
            || application(state, &mut tx, a).await? != self.application
        {
            return Ok(None);
        }
        let Some(contents) = record.checked(&mut tx, state, a).await? else {
            // Release the reader before taking an exclusive lock. A review
            // or an evidence edit may have committed in between.
            tx.rollback().await.map_err(database)?;
            let mut tx = begin(state).await?;
            let mut current = Record::for_update(&mut tx, tenant, record.id).await?;
            if current.state == "certified"
                && current.visible(&mut tx, a).await?
                && application(state, &mut tx, a).await? == self.application
            {
                current.checked_for_update(&mut tx, state, a).await?;
            }
            tx.commit().await.map_err(database)?;
            return Ok(None);
        };
        let mark = dto::CertificationDto {
            id: record.id,
            reviewed_at: record.reviewed_at.ok_or_else(storage)?.to_rfc3339(),
        };
        let response = if let Some(id) = &self.session {
            let mut reply: dto::CoveredTurnResponse =
                serde_json::from_value(contents.reply).map_err(|_| storage())?;
            reply.execution = None;
            let turn = &mut reply.turn;
            turn.session_id = id.clone();
            turn.shortened_stages.clear();
            let c = turn.completion.as_mut().ok_or_else(storage)?;
            c.certification = Some(mark);
            c.input_tokens = 0;
            c.output_tokens = 0;
            c.model_context = None;
            if let Some(report) = &mut c.verification {
                report.retries = 0
            }
            if let Some(h) = &mut turn.hierarchy {
                for layer in &mut h.layers {
                    layer.elapsed_ms = 0
                }
            }
            // The source turn also records the memory version of each fact
            // layer, which the reply does not show.
            let mut hierarchy: Option<Value> = sqlx::query_scalar(
                "SELECT hierarchy FROM session_turns
                  WHERE tenant_id=$1 AND session_id=$2 AND ordinal=1",
            )
            .bind(tenant)
            .bind(&record.session_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(database)?;
            for layer in hierarchy
                .iter_mut()
                .filter_map(|h| h["layers"].as_array_mut())
                .flatten()
            {
                layer["elapsed_ms"] = 0.into();
            }
            // Never allocate MAX(ordinal)+1 on this path. Even an old replica
            // racing us can win ordinal 1, in which case we answer normally.
            let inserted = sqlx::query(
                "INSERT INTO session_turns(tenant_id,session_id,ordinal,uid,query,
                collections_searched,hits,envelope,completion,hierarchy,skipped,mcp_invocation_id,application_jti)
                SELECT $1,$2,1,$3,$4,$5,$6,$7,$8,$9,'[]'::jsonb,$10,$12
                FROM sessions WHERE tenant_id=$1 AND id=$2 AND uid=$3 AND state='open'
                 AND runbook_ref=$11 AND last_turn_at IS NULL
                 AND NOT EXISTS(SELECT FROM session_turns WHERE tenant_id=$1 AND session_id=$2)
                ON CONFLICT DO NOTHING",
            )
            .bind(tenant)
            .bind(id)
            .bind(&a.uid)
            .bind(&self.question)
            .bind(&turn.collections_searched)
            .bind(json!(turn.hits))
            .bind(json!(turn.envelopes))
            .bind(json!(turn.completion))
            .bind(hierarchy)
            .bind(crate::mcp_generation::current().map(|ctx| ctx.invocation_id.clone()))
            .bind(&self.runbook)
            .bind(crate::applications::is_application_token(&a.jti).then_some(&a.jti))
            .execute(&mut *tx)
            .await
            .map_err(database)?
            .rows_affected();
            if inserted != 1 {
                return Ok(None);
            }
            let updated=sqlx::query("UPDATE sessions SET last_turn_at=clock_timestamp() WHERE tenant_id=$1 AND id=$2 AND state='open'")
                .bind(tenant).bind(id).execute(&mut *tx).await.map_err(database)?.rows_affected();
            if updated != 1 {
                return Ok(None);
            }
            Reused::Turn(Box::new(reply))
        } else {
            let mut reply: CollectionQueryResponse =
                serde_json::from_value(contents.reply).map_err(|_| storage())?;
            reply.certification = Some(mark);
            reply.answer.input_tokens = 0;
            reply.answer.output_tokens = 0;
            reply.answer.model_context = None;
            reply.shortened_stages.clear();
            reply.execution = None;
            reply.effective_on = Utc::now().date_naive().to_string();
            Reused::Query(Box::new(reply))
        };
        sqlx::query("INSERT INTO certified_answer_usage(tenant_id,answer_id,uid,session_id,runbook_ref,collections)
            VALUES($1,$2,$3,$4,$5,$6)")
            .bind(tenant).bind(record.id).bind(&a.uid).bind(&self.session).bind(&self.runbook)
            .bind(self.collections.keys().collect::<Vec<_>>()).execute(&mut *tx).await.map_err(database)?;
        tx.commit().await.map_err(database)?;
        state.metrics.inc(
            "munarium_certified_answers_total",
            crate::metrics::labels(&[(
                "path",
                if self.session.is_some() {
                    "turn"
                } else {
                    "query"
                },
            )]),
        );
        Ok(Some(response))
    }
}
