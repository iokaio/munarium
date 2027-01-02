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
            let mut grants = store::grants(&mut *tx, tenant, app, after.as_deref().unwrap_or(""))
                .await
                .map_err(storage("list_grants"))?;
            let more = grants.len() > 50;
            grants.truncate(50);
            let next = if more {
                grants.last().map(|g| &g["jti"])
            } else {
                None
            };
            json!({"application_id":app,"grants":grants,"next":next})
        }
        Action::Receipt { operation_id } => Operation::new(tenant, app, operation_id)
            .0
            .receipt(&mut *tx)
            .await
            .map_err(storage("grant_receipt"))?
            .ok_or_else(missing)?,
        Action::Revoke { operation_id, jti } => {
            let op = Operation::new(tenant, app, operation_id);
            if let Some(receipt) = op.begin(&mut tx, &req).await? {
                return Ok(response(receipt));
            }
            let (revision, signing) = store::revoke_grant(&mut *tx, tenant, app, jti)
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
