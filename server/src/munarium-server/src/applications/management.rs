// SPDX-License-Identifier: Apache-2.0
//! Application-key authenticated receipt lookup, revocation and bounded listing.
use super::*;

#[derive(Serialize, Deserialize, ToSchema)]
pub struct GrantCommand {
    tenant: String,
    application_id: String,
    #[serde(flatten)]
    action: Action,
}
#[derive(Serialize, Deserialize, ToSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    List { after: Option<String> },
    Revoke { operation_id: String, jti: String },
    Receipt { operation_id: String },
}

#[utoipa::path(post,path="/v1/application-grants",tag="access-tokens",request_body=GrantCommand,
    responses((status=200,description="Own grants or a public operation receipt. No bearer values.",body=Object),
    (status=401,description="Application key refused"),(status=404,description="No such grant or operation"),
    (status=422,description="Operation ID reused with other inputs")))]
pub async fn manage_application_grants(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    axum::Extension(request_id): axum::Extension<crate::middleware::RequestId>,
    input: std::result::Result<Json<GrantCommand>, axum::extract::rejection::JsonRejection>,
) -> std::result::Result<Response, ApiError> {
    let Json(req) = input.map_err(|_| invalid())?;
    if matches!(req.action, Action::Revoke { .. }) {
        crate::dashboard::approvals::guard(&state, "token.revoke")?;
    }
    let tenant = &req.tenant;
    let app = &req.application_id;
    let key = VerifiedKey::read(&state, &headers, tenant, app).await?;
    let (mut tx, _row) = match key.admit_and_lock(&state).await {
        Ok(locked) => locked,
        Err(refusal) => return Ok(refusal.into_response()),
    };
    let value = match &req.action {
        Action::List { after } => {
            let mut grants:Vec<Value>=sqlx::query_scalar(
                "SELECT jsonb_build_object('jti',jti,'kind',grant_kind,'subject',grant_subject,
                  'purpose',grant_purpose,'rule_id',grant_rule,'revision',application_revision,
                  'policy_revision',grant_revision,'scopes',scopes,'access_level',access_level,
                  'compartments',compartments,'runbooks',runbook_refs,'expires_at',extract(epoch from expires_at)::bigint,
                  'revoked',revoked_at IS NOT NULL)
                 FROM access_tokens WHERE tenant_id=$1 AND application_id=$2 AND grant_kind IS NOT NULL
                 AND jti>$3 ORDER BY jti LIMIT 51"
            ).bind(tenant).bind(app).bind(after.as_deref().unwrap_or("")).fetch_all(&mut *tx)
            .await.map_err(storage("list_grants"))?;
            let more = grants.len() > 50;
            grants.truncate(50);
            let next = if more {
                grants.last().map(|g| &g["jti"])
            } else {
                None
            };
            json!({"application_id":app,"grants":grants,"next":next})
        }
        Action::Receipt { operation_id } => sqlx::query_scalar::<_, Value>(
            "SELECT receipt FROM application_operations
                WHERE tenant_id=$1 AND actor=$2 AND operation_id=$3",
        )
        .bind(tenant)
        .bind(app)
        .bind(operation_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(storage("grant_receipt"))?
        .ok_or_else(missing)?,
        Action::Revoke { operation_id, jti } => {
            let op = Operation {
                tenant,
                actor: app,
                operation: operation_id,
            };
            if let Some(receipt) = op.begin(&mut tx, &req).await? {
                return Ok(response(receipt));
            }
            let (revision, signing): (i64, String) = sqlx::query_as(
                "UPDATE access_tokens SET revoked_at=coalesce(revoked_at,clock_timestamp())
                 WHERE tenant_id=$1 AND application_id=$2 AND jti=$3 AND grant_kind IS NOT NULL
                 RETURNING application_revision,signing_id",
            )
            .bind(tenant)
            .bind(app)
            .bind(jti)
            .fetch_optional(&mut *tx)
            .await
            .map_err(storage("revoke_grant"))?
            .ok_or_else(missing)?;
            let receipt = json!({"application_id":app,"operation_id":operation_id,"jti":jti,"revoked":true,"revision":revision,"signing_id":signing,"key_id":key.key_id});
            op.finish(&mut tx, &receipt).await?;
            op.audit_grant(&mut tx, revision, "grant_revoked", &receipt, &request_id.0)
                .await?;
            receipt
        }
    };
    tx.commit()
        .await
        .map_err(storage("commit_grant_operation"))?;
    Ok(response(value))
}
