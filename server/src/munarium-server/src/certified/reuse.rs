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
            store::invalidate(&mut **tx, &a.tenant_id, self.id)
                .await
                .map_err(database)?;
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
        let Some(record) = store::certified(&mut *tx, tenant, &self.key, RULE)
            .await
            .map_err(database)?
        else {
            return Ok(None);
        };
        let mut record = Record(record);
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
            let mut hierarchy =
                session_turns::first_hierarchy(&mut tx, tenant, record.session_id.as_deref())
                    .await
                    .map_err(database)?;
            for layer in hierarchy
                .iter_mut()
                .filter_map(|h| h["layers"].as_array_mut())
                .flatten()
            {
                layer["elapsed_ms"] = 0.into();
            }
            // Only as turn 1 of an open session that has none. If another turn
            // is first, we answer normally.
            let first = session_turns::NewTurn {
                tenant,
                session: id,
                uid: &a.uid,
                query: &self.question,
                collections: &turn.collections_searched,
                hits: json!(turn.hits),
                envelopes: json!(turn.envelopes),
                completion: Some(json!(turn.completion)),
                hierarchy,
                skipped: json!([]),
                mcp_invocation: crate::mcp_generation::current()
                    .map(|ctx| ctx.invocation_id.clone()),
                application_jti: crate::applications::is_application_token(&a.jti)
                    .then_some(a.jti.as_str()),
            };
            if !session_turns::record_first(&mut tx, &first, self.runbook.as_deref())
                .await
                .map_err(database)?
            {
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
        let usage = store::Use {
            answer: record.id,
            uid: &a.uid,
            session: self.session.as_deref(),
            runbook: self.runbook.as_deref(),
            collections: &self.collections.keys().collect::<Vec<_>>(),
        };
        store::record_use(&mut *tx, tenant, &usage)
            .await
            .map_err(database)?;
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
