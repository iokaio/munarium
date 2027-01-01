// SPDX-License-Identifier: Apache-2.0
use super::*;
use munarium_core::{
    storage::StoredFinding,
    types::{Claim, ClaimStatus},
};
use munarium_store_mem::MemStore;
use sqlx::types::Json as DbJson;
use std::collections::HashMap;

#[derive(Default)]
pub(super) struct Outcome {
    pub(super) rows: Vec<ReviewDetail>,
    pub(super) saved: Option<ReviewAction>,
}

#[derive(Default)]
pub(in crate::curation::store) struct Streams {
    actions: HashMap<String, Vec<ReviewAction>>,
    receipts: HashMap<String, (String, ReviewAction)>,
}

#[derive(sqlx::FromRow, Default)]
struct Row {
    id: String,
    kind: String,
    author: Option<String>,
    author_kind: Option<DbJson<IdentityKind>>,
    version_id: Option<String>,
    collections: Vec<String>,
    ended_by: Option<String>,
    subject: Option<Value>,
    latest: Option<DbJson<ReviewAction>>,
    verified: bool,
}
impl Row {
    fn assigned_to(&self, r: &Reviewer) -> bool {
        self.latest.as_deref().is_some_and(|a| {
            a.input.action == "assign"
                && a.actor == r.access.uid
                && a.asserted == r.asserted
                && a.issuer == r.issuer
        })
    }

    fn into_detail(self) -> ReviewDetail {
        let last = self.latest.as_deref();
        let head = last.map_or(0, |a| a.head);
        let assignee = last
            .filter(|a| a.input.action == "assign")
            .map(|a| a.actor.clone());
        let decided = last.is_some_and(|a| a.input.action == "decide");
        let state = if self.ended_by.is_some() {
            "ended"
        } else if decided {
            "decided"
        } else if assignee.is_some() {
            "assigned"
        } else {
            "unassigned"
        };
        let item = ReviewItem {
            id: self.id,
            kind: self.kind,
            version_id: self.version_id,
            collections: self.collections,
            author_unknown: self.author.is_none(),
            author_kind: self.author_kind.map(|v| v.0).unwrap_or_default(),
            separation_checked: last.is_some_and(|a| a.separation_checked),
            author: self.author,
            state: state.into(),
            ended_by: self.ended_by,
            assignee,
            head,
        };
        ReviewDetail {
            item,
            subject: self.subject,
            history: vec![],
            next_before: None,
        }
    }
}

fn attach_history(d: &mut ReviewDetail, mut actions: Vec<ReviewAction>) {
    let size = Limit::ReviewPage.default_value() as usize;
    if actions.len() > size {
        actions.truncate(size);
        d.next_before = actions.last().map(|a| a.head);
    }
    actions.reverse();
    d.history = actions;
}

fn replay(hash: &str, record: ReviewAction, w: &Write<'_>) -> Result<ReviewAction> {
    if hash != w.hash {
        return Err(KernelError::IdempotencyMismatch);
    }
    Ok(record)
}

// Match the SQL ordering: kind, native numeric ID, then claim ID. Reject
// aliases such as finding-01 before looking up an operation key.
fn key(id: &str) -> Option<(&str, i64, &str)> {
    let (kind, raw) = id.split_once('-')?;
    match kind {
        "dispute" if !raw.is_empty() => Some((kind, 0, raw)),
        "finding" | "flag" | "proposal" | "certification" => {
            let n = raw.parse::<i64>().ok()?;
            (n > 0 && raw == n.to_string()).then_some((kind, n, ""))
        }
        _ => None,
    }
}

async fn select(
    tx: &mut Transaction<'_, Postgres>,
    session_idle_ttl_secs: u64,
    q: &Selection<'_>,
    w: Option<&Write<'_>>,
) -> Result<Vec<Row>> {
    let r = q.reviewer;
    let a = &r.access;
    let tenant = &a.tenant_id;
    let f = &q.filters;
    let step = Limit::ReviewPage.max() as usize;
    let mut result = Vec::new();
    let (kind, number, claim) = key(&q.after).unwrap_or_default();
    let mut after = (kind.to_owned(), number, claim.to_owned());
    loop {
        let batch = if let Some(id) = q.id {
            let (kind, number, claim) = key(id).ok_or_else(missing_item)?;
            vec![(kind.to_owned(), number, claim.to_owned())]
        } else {
            sqlx::query_as::<_, (String, i64, String)>(include_str!("review_batch.sql"))
                .bind(tenant)
                .bind(r.lineage)
                .bind(&f.kind)
                .bind(&after.0)
                .bind(after.1)
                .bind(&after.2)
                .bind(step as i64)
                .bind(f.collection.is_none())
                .bind(&f.state)
                .bind(&f.assignee)
                .fetch_all(&mut **tx)
                .await
                .map_err(db("review_batch"))?
        };
        let Some(last) = batch.last() else { break };
        after = last.clone();
        let mut claims = Vec::new();
        let mut findings = Vec::new();
        let mut records = Vec::new();
        let mut certifications = Vec::new();
        for (kind, number, claim) in &batch {
            match kind.as_str() {
                "certification" => certifications.push(*number),
                "dispute" => claims.push(claim.as_str()),
                "finding" => findings.push(*number),
                "flag" | "proposal" => records.push(*number),
                _ => return Err(storage()),
            }
        }
        let rows = sqlx::query_as::<_, Row>(include_str!("review.sql"))
            .bind(tenant)
            .bind(r.lineage)
            .bind(a.level)
            .bind(&a.compartments)
            .bind(&a.runbooks)
            .bind(&claims)
            .bind(q.id)
            .bind((q.limit - result.len()) as i64)
            .bind(&f.kind)
            .bind(&f.collection)
            .bind(&f.state)
            .bind(&f.assignee)
            .bind(w.and_then(|v| v.change.superseding_claim.as_deref()))
            .bind(w.and_then(|v| v.change.vocabulary_revision))
            .bind(session_idle_ttl_secs as f64)
            .bind(&findings)
            .bind(&records)
            .bind(&certifications)
            .fetch_all(&mut **tx)
            .await
            .map_err(db("select_reviews"))?;
        result.extend(rows);
        if q.id.is_some() || result.len() >= q.limit || batch.len() < step {
            break;
        }
    }
    Ok(result)
}

/// `ledger` holds the claims and findings of the tenant with the memory store.
pub(super) async fn run(
    records: &Records,
    ledger: Option<Arc<MemStore>>,
    q: &Selection<'_>,
    w: Option<&Write<'_>>,
) -> Result<Outcome> {
    let tenant = &q.reviewer.access.tenant_id;
    match Store::open(records, tenant, w.is_some()).await? {
        Store::Mem(mut mem) => {
            let t = mem.tenants.entry(tenant.clone()).or_default();
            if let Some(ledger) = ledger.filter(|_| q.reviewer.lineage) {
                ledger
                    .with_review_ledger(|claims, findings| memory(t, q, w, claims, findings))
                    .await
            } else {
                memory(t, q, w, &HashMap::new(), &HashMap::new())
            }
        }
        Store::Pg(mut tx) => {
            let r = q.reviewer;
            let rows = select(&mut tx, records.session_idle_ttl_secs, q, w).await?;
            let mut out = Outcome::default();
            for row in rows {
                let verified = row.verified;
                let own = row.assigned_to(r);
                let mut d = row.into_detail();
                let id = &d.item.id;
                if let Some(w) = w {
                    let prior = sqlx::query_as::<_, (String, DbJson<ReviewAction>)>(
                        "SELECT request_hash, record FROM review_actions
                         WHERE tenant_id=$1 AND operation_key=$2",
                    )
                    .bind(tenant)
                    .bind(w.key)
                    .fetch_optional(&mut *tx)
                    .await
                    .map_err(db("replay_review"))?;
                    if let Some((hash, action)) = prior {
                        out.saved = Some(replay(&hash, action.0, w)?);
                    } else {
                        let action = transition(r, &d, &w.change, verified, own)?;
                        sqlx::query(
                            "INSERT INTO review_actions
                                (tenant_id,item,head,operation_key,request_hash,record)
                             VALUES ($1,$2,$3,$4,$5,$6)",
                        )
                        .bind(tenant)
                        .bind(id)
                        .bind(action.head)
                        .bind(w.key)
                        .bind(&w.hash)
                        .bind(DbJson(&action))
                        .execute(&mut *tx)
                        .await
                        .map_err(db("append_review"))?;
                        out.saved = Some(action);
                    }
                } else if q.id.is_some() {
                    let history = sqlx::query_scalar::<_, DbJson<ReviewAction>>(
                        "SELECT record FROM review_actions
                         WHERE tenant_id=$1 AND item=$2 AND head<$3 ORDER BY head DESC LIMIT $4",
                    )
                    .bind(tenant)
                    .bind(id)
                    .bind(q.before)
                    .bind(Limit::ReviewPage.default_value() as i64 + 1)
                    .fetch_all(&mut *tx)
                    .await
                    .map_err(db("review_history"))?;
                    attach_history(&mut d, history.into_iter().map(|v| v.0).collect());
                }
                out.rows.push(d);
            }
            if q.id.is_some() && out.rows.is_empty() {
                return Err(missing_item());
            }
            tx.commit().await.map_err(db("finish_review"))?;
            Ok(out)
        }
    }
}

fn memory(
    t: &mut Tenant,
    q: &Selection<'_>,
    w: Option<&Write<'_>>,
    claims: &HashMap<String, Vec<Claim>>,
    findings: &HashMap<String, Vec<(usize, StoredFinding)>>,
) -> Result<Outcome> {
    let mut out = Outcome::default();
    let mut verified = false;
    let mut own = false;
    let f = &q.filters;
    let mut add = |mut row: Row| {
        if q.id.is_some_and(|id| id != row.id) || key(&row.id) <= key(&q.after) {
            return;
        }
        row.latest = t
            .reviews
            .actions
            .get(&row.id)
            .and_then(|v| v.last())
            .cloned()
            .map(DbJson);
        let link = row.verified;
        if q.id.is_some() {
            own = row.assigned_to(q.reviewer);
        }
        let d = row.into_detail();
        let i = &d.item;
        if q.id.is_none()
            && (f.kind.as_ref().is_some_and(|k| *k != i.kind)
                || f.collection
                    .as_ref()
                    .is_some_and(|c| !i.collections.contains(c))
                || f.assignee
                    .as_ref()
                    .is_some_and(|s| Some(s) != i.assignee.as_ref())
                || !match f.state.as_deref().unwrap_or("open") {
                    "open" => matches!(i.state.as_str(), "assigned" | "unassigned"),
                    "all" => true,
                    s => s == i.state,
                })
        {
            return;
        }
        verified = link;
        out.rows.push(d);
    };
    let direct = q.id.is_some();
    let link = w.and_then(|w| w.change.superseding_claim.as_deref());
    let revision = w.and_then(|w| w.change.vocabulary_revision);
    let successors = claims
        .values()
        .flatten()
        .filter_map(|c| c.supersedes_id.as_deref())
        .collect::<HashSet<_>>();
    for claim in claims
        .values()
        .flatten()
        .filter(|c| c.status == ClaimStatus::Disputed)
    {
        let id = format!("dispute-{}", claim.id);
        if q.id.is_some_and(|i| i != id) {
            continue;
        }
        add(Row {
            id,
            kind: "dispute".into(),
            version_id: Some(claim.version_id.clone()),
            ended_by: successors
                .contains(claim.id.as_str())
                .then(|| "superseded".into()),
            subject: if direct {
                Some(serde_json::to_value(claim).map_err(|_| storage())?)
            } else {
                None
            },
            verified: revision.is_none()
                && link.is_some_and(|l| {
                    claims
                        .values()
                        .flatten()
                        .any(|c| c.id == l && c.supersedes_id.as_ref() == Some(&claim.id))
                }),
            ..Default::default()
        });
    }
    for (version, rows) in findings {
        for (number, finding) in rows {
            let id = format!("finding-{number}");
            if q.id.is_some_and(|i| i != id) {
                continue;
            }
            add(Row {
                id,
                kind: "finding".into(),
                version_id: Some(version.clone()),
                subject: direct
                    .then(|| serde_json::json!({"seq":finding.seq,"finding":finding.finding})),
                ..Default::default()
            });
        }
    }
    let mut ends = HashMap::new();
    for record in t.records.values() {
        match record.content.link() {
            Some(RecordLink::Withdraws(id)) => {
                ends.insert(*id, "withdrawn");
            }
            Some(RecordLink::Corrects(id)) => {
                ends.entry(*id).or_insert("corrected");
            }
            None => {}
        }
    }
    let a = &q.reviewer.access;
    let visible = |c: &Collection| {
        !c.withheld && c.status == "active" && a.permits(c.access_level, &c.compartments)
    };
    for record in t.records.values() {
        if matches!(record.content.link(), Some(RecordLink::Withdraws(_))) {
            continue;
        }
        let (kind, collections, linked) = match &record.content {
            RecordContent::Answer(s) => {
                if !a.permits_runbook(s.runbook_ref.split('@').next().unwrap_or_default())
                    || s.collections_searched.is_empty()
                    || !t
                        .turns
                        .get(&(s.feedback.session_id.clone(), s.feedback.ordinal))
                        .is_some_and(|turn| turn.uid == record.author)
                    || s.source_ids
                        .iter()
                        .chain(s.citations.iter().map(|c| &c.source_id))
                        .any(|id| t.denied.contains(id))
                {
                    continue;
                }
                let Some(ids) = s
                    .collections_searched
                    .iter()
                    .map(|name| {
                        t.collections
                            .values()
                            .find(|c| &c.name == name && visible(c))
                            .map(|c| c.id.clone())
                    })
                    .collect::<Option<Vec<_>>>()
                else {
                    continue;
                };
                ("flag", ids, false)
            }
            RecordContent::Vocabulary(v) => {
                let Some(c) = t.collections.get(&v.collection_id).filter(|c| visible(c)) else {
                    continue;
                };
                (
                    "proposal",
                    vec![c.id.clone()],
                    link.is_none() && revision == Some(c.revision) && c.revision > v.revision,
                )
            }
        };
        let ended_by = ends.get(&record.id).map(|s| s.to_string());
        add(Row {
            id: format!("{kind}-{}", record.id),
            kind: kind.into(),
            collections,
            author: Some(record.author.clone()),
            author_kind: Some(DbJson(record.author_kind)),
            subject: if direct && ended_by.is_none() {
                Some(serde_json::to_value(record).map_err(|_| storage())?)
            } else {
                None
            },
            ended_by,
            verified: linked,
            ..Default::default()
        });
    }
    out.rows
        .sort_by(|a, b| key(&a.item.id).cmp(&key(&b.item.id)));
    out.rows.truncate(q.limit);
    if let Some(id) = q.id {
        let d = out.rows.first_mut().ok_or_else(missing_item)?;
        if let Some(w) = w {
            out.saved = Some(
                if let Some((hash, action)) = t.reviews.receipts.get(w.key) {
                    replay(hash, action.clone(), w)?
                } else {
                    let action = transition(q.reviewer, d, &w.change, verified, own)?;
                    t.reviews
                        .actions
                        .entry(id.into())
                        .or_default()
                        .push(action.clone());
                    t.reviews
                        .receipts
                        .insert(w.key.into(), (w.hash.clone(), action.clone()));
                    action
                },
            );
        } else if let Some(actions) = t.reviews.actions.get(id) {
            attach_history(
                d,
                actions
                    .iter()
                    .rev()
                    .filter(|a| a.head < q.before)
                    .take(Limit::ReviewPage.default_value() as usize + 1)
                    .cloned()
                    .collect(),
            );
        }
    }
    Ok(out)
}
