// SPDX-License-Identifier: Apache-2.0
//! Immutable audit payloads. Only the capture site decides which JSON
//! values are bodies. Summaries and redaction markers stay in the row.
mod cleanup;
mod settings;
#[cfg(test)]
mod tests;
pub(crate) use settings::{command, start};

use super::{Pending, Phase};
use munarium_store_objects::audit_bodies::{AuditBodies, Body};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::PgPool;
use std::{sync::Arc, time::Duration};
use uuid::Uuid;

pub(crate) type Storage = Arc<AuditBodies>;

#[derive(Serialize, Deserialize)]
struct Span {
    object: Uuid,
    object_bytes: u64,
    offset: u64,
    len: u64,
    sha256: String,
}

impl From<Body> for Span {
    fn from(body: Body) -> Self {
        Self {
            object: body.object,
            object_bytes: body.object_bytes,
            offset: body.offset,
            len: body.len,
            sha256: hex::encode(body.sha256),
        }
    }
}

impl Span {
    fn summary(&self) -> Value {
        json!({"bytes_len":self.len,"sha256":self.sha256})
    }
    async fn load(
        &self,
        store: &AuditBodies,
        range: Uuid,
        tenant: &str,
        summary: &Value,
    ) -> Result<Value, ()> {
        if summary != &self.summary() {
            return Err(());
        }
        let body = Body {
            object: self.object,
            object_bytes: self.object_bytes,
            offset: self.offset,
            len: self.len,
            sha256: hex::decode(&self.sha256)
                .map_err(|_| ())?
                .try_into()
                .map_err(|_| ())?,
        };
        let bytes = store
            .read(range, tenant, &body, store.settings().group_bytes)
            .await
            .map_err(|_| ())?;
        serde_json::from_slice(&bytes).map_err(|_| ())
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Links {
    pub(crate) range: Uuid,
    id: String,
    request: Option<Span>,
    response: Option<Span>,
}

impl Links {
    pub(crate) fn decode(links: Value, id: &str) -> Result<Self, ()> {
        let links: Self = serde_json::from_value(links).map_err(|_| ())?;
        if links.id != id {
            return Err(());
        }
        Ok(links)
    }
    // Difference from the JSON size of the inline digest summaries.
    pub(crate) fn adjust(&self, mut bytes: usize) -> Result<usize, ()> {
        for span in [&self.request, &self.response].into_iter().flatten() {
            bytes = bytes
                .checked_sub(span.summary().to_string().len())
                .ok_or(())?
                .checked_add(usize::try_from(span.len).map_err(|_| ())?)
                .ok_or(())?;
        }
        Ok(bytes)
    }
    pub(crate) async fn hydrate(
        &self,
        store: &AuditBodies,
        tenant: &str,
        request: &mut Option<Value>,
        response: &mut Option<Value>,
    ) -> Result<(), ()> {
        for (span, value) in [(&self.request, request), (&self.response, response)] {
            if let Some(span) = span {
                *value = Some(
                    span.load(store, self.range, tenant, value.as_ref().ok_or(())?)
                        .await?,
                );
            }
        }
        Ok(())
    }
}

// Each job owns the encoded bytes already charged to its rows. The store
// limits simultaneous upload and verification buffers across all groups.
pub(super) async fn prepare(
    store: &Storage,
    pool: &PgPool,
    rows: &mut [Pending],
) -> Result<(), ()> {
    use std::collections::BTreeMap;
    let stamps: Vec<_> = rows.iter().map(|r| r.stamp.at).collect();
    let placement: Vec<Option<Uuid>> =
        munarium_store_pg::interaction_bodies::placements(pool, &stamps)
            .await
            .map_err(|_| ())?;
    let mut groups = BTreeMap::new();
    let mut jobs = tokio::task::JoinSet::new();
    for (n, (row, range)) in rows.iter_mut().zip(placement).enumerate() {
        let Some(range) = range else { continue };
        if row.phase != Phase::Result {
            continue;
        }
        row.links = Some(Links {
            range,
            id: row.stamp.id.clone(),
            request: None,
            response: None,
        });
        for (side, text) in [(0, &mut row.request), (1, &mut row.response)] {
            if row.row.captured[side] {
                if let Some(body) = text.take() {
                    groups
                        .entry((range, row.row.tenant_id.clone()))
                        .or_insert_with(Vec::new)
                        .push((n, side, body));
                }
            }
        }
    }
    for ((range, tenant), group) in groups {
        let store = store.clone();
        jobs.spawn(async move {
            let bytes: Vec<_> = group.iter().map(|(_, _, v)| v.as_bytes()).collect();
            let result = store.write(range, &tenant, &bytes).await;
            (group, result)
        });
    }
    while let Some(job) = jobs.join_next().await {
        let (group, result) = job.map_err(|_| ())?;
        match result {
            Ok(spans) => {
                for ((n, side, _), body) in group.into_iter().zip(spans) {
                    let item = &mut rows[n];
                    let links = item.links.as_mut().ok_or(())?;
                    let span = Span::from(body);
                    let summary = Some(span.summary().to_string().into_boxed_str());
                    if side == 0 {
                        links.request = Some(span);
                        item.request = summary
                    } else {
                        links.response = Some(span);
                        item.response = summary
                    }
                }
            }
            Err(_) => {
                for (n, _, _) in group {
                    rows[n].failed = true;
                }
            }
        }
    }
    Ok(())
}
