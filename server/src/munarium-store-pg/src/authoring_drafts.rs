// SPDX-License-Identifier: Apache-2.0
//! Drafts of a runbook with its shapes: the answers of the interview and the
//! documents made from them. A deleted draft stays in the table and is found
//! by none of these functions.

use crate::storage_err;
use munarium_core::Result;
use serde_json::Value;
use sqlx::PgPool;
use std::collections::BTreeMap;

/// The text of each document by its path.
pub type Documents = BTreeMap<String, String>;

pub struct Drafts<'a> {
    pub pool: &'a PgPool,
    pub tenant: &'a str,
}

pub struct Draft {
    pub draft_id: String,
    pub name: String,
    pub pattern_id: Option<String>,
    pub state: String,
    pub answers: Value,
    pub documents: Documents,
    pub findings: Option<Value>,
    pub assist_note: Option<String>,
    pub created_by: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(sqlx::FromRow)]
struct Row {
    name: String,
    pattern_id: Option<String>,
    state: String,
    answers: Value,
    documents: Value,
    findings: Option<Value>,
    assist_note: Option<String>,
    created_by: String,
    created_at: String,
    updated_at: String,
}

#[derive(sqlx::FromRow)]
pub struct Summary {
    pub draft_id: String,
    pub name: String,
    pub state: String,
    pub pattern_id: Option<String>,
    pub created_by: String,
    pub updated_at: String,
}

pub struct NewDraft<'a> {
    pub draft_id: &'a str,
    pub name: &'a str,
    pub pattern_id: Option<&'a str>,
    pub state: &'a str,
    pub documents: &'a Documents,
    pub created_by: &'a str,
}

/// What changes in a draft. `None` keeps the stored value.
pub struct Change<'a> {
    pub state: &'a str,
    pub answers: Option<Value>,
    pub documents: Option<&'a Documents>,
    pub findings: Option<Value>,
    /// `Some(None)` removes the note.
    pub assist_note: Option<Option<&'a str>>,
}

fn from_json(documents: &Value) -> Documents {
    let Some(documents) = documents.as_object() else {
        return Documents::new();
    };
    documents
        .iter()
        .filter_map(|(path, text)| Some((path.clone(), text.as_str()?.to_string())))
        .collect()
}

fn to_json(documents: &Documents) -> Value {
    documents
        .iter()
        .map(|(path, text)| (path.clone(), Value::String(text.clone())))
        .collect()
}

impl Drafts<'_> {
    pub async fn find(&self, draft_id: &str) -> Result<Option<Draft>> {
        let row: Option<Row> = sqlx::query_as(
            "SELECT name, pattern_id, state, answers, documents, findings, assist_note,
                    created_by, created_at::text, updated_at::text
               FROM authoring_drafts
              WHERE tenant_id = $1 AND draft_id = $2 AND status = 'active'",
        )
        .bind(self.tenant)
        .bind(draft_id)
        .fetch_optional(self.pool)
        .await
        .map_err(storage_err)?;
        Ok(row.map(|row| Draft {
            draft_id: draft_id.to_string(),
            name: row.name,
            pattern_id: row.pattern_id,
            state: row.state,
            answers: row.answers,
            documents: from_json(&row.documents),
            findings: row.findings,
            assist_note: row.assist_note,
            created_by: row.created_by,
            created_at: row.created_at,
            updated_at: row.updated_at,
        }))
    }

    /// The latest change first.
    pub async fn list(&self) -> Result<Vec<Summary>> {
        sqlx::query_as(
            "SELECT draft_id, name, state, pattern_id, created_by, updated_at::text
               FROM authoring_drafts
              WHERE tenant_id = $1 AND status = 'active'
              ORDER BY authoring_drafts.updated_at DESC",
        )
        .bind(self.tenant)
        .fetch_all(self.pool)
        .await
        .map_err(storage_err)
    }

    pub async fn create(&self, new: NewDraft<'_>) -> Result<()> {
        sqlx::query(
            "INSERT INTO authoring_drafts
                 (tenant_id, draft_id, name, pattern_id, state, documents, created_by)
             VALUES ($1, $2, $3, $4, $5, $6, $7)",
        )
        .bind(self.tenant)
        .bind(new.draft_id)
        .bind(new.name)
        .bind(new.pattern_id)
        .bind(new.state)
        .bind(to_json(new.documents))
        .bind(new.created_by)
        .execute(self.pool)
        .await
        .map_err(storage_err)?;
        Ok(())
    }

    pub async fn update(&self, draft_id: &str, change: Change<'_>) -> Result<()> {
        sqlx::query(
            "UPDATE authoring_drafts
                SET state = $3,
                    answers = COALESCE($4, answers),
                    documents = COALESCE($5, documents),
                    findings = COALESCE($6, findings),
                    assist_note = CASE WHEN $7 THEN $8 ELSE assist_note END,
                    updated_at = now()
              WHERE tenant_id = $1 AND draft_id = $2 AND status = 'active'",
        )
        .bind(self.tenant)
        .bind(draft_id)
        .bind(change.state)
        .bind(change.answers)
        .bind(change.documents.map(to_json))
        .bind(change.findings)
        .bind(change.assist_note.is_some())
        .bind(change.assist_note.flatten())
        .execute(self.pool)
        .await
        .map_err(storage_err)?;
        Ok(())
    }

    pub async fn set_pattern(&self, draft_id: &str, pattern_id: Option<&str>) -> Result<()> {
        sqlx::query(
            "UPDATE authoring_drafts SET pattern_id = $3, updated_at = now()
              WHERE tenant_id = $1 AND draft_id = $2 AND status = 'active'",
        )
        .bind(self.tenant)
        .bind(draft_id)
        .bind(pattern_id)
        .execute(self.pool)
        .await
        .map_err(storage_err)?;
        Ok(())
    }

    /// False if there is no such draft.
    pub async fn delete(&self, draft_id: &str) -> Result<bool> {
        let updated = sqlx::query(
            "UPDATE authoring_drafts SET status = 'deleted', updated_at = now()
              WHERE tenant_id = $1 AND draft_id = $2 AND status = 'active'",
        )
        .bind(self.tenant)
        .bind(draft_id)
        .execute(self.pool)
        .await
        .map_err(storage_err)?;
        Ok(updated.rows_affected() > 0)
    }
}
