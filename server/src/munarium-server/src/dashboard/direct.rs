// SPDX-License-Identifier: Apache-2.0
//! The browser sees a random attempt binding and, after authorization,
//! only the normal revocable session handle.

use super::*;
use crate::console_oidc::{self, Direct};
use crate::console_sessions::{self as sessions, ProxySignIn, SessionCreation};
use axum::http::{header, HeaderValue};

fn cookie_name(secure: bool) -> &'static str {
    if secure {
        "__Host-munarium_oidc"
    } else {
        "__munarium_oidc"
    }
}

fn cookie(secure: bool, value: &str, age: u32) -> String {
    let name = cookie_name(secure);
    let flags = if secure { "; Secure" } else { "" };
    format!("{name}={value}; Max-Age={age}; HttpOnly; SameSite=Lax; Path=/{flags}")
}

pub(super) fn protect(mut response: Response) -> Response {
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    response
}

pub(super) fn refuse(state: &AppState, reason: &'static str) -> Response {
    let id = uuid::Uuid::now_v7();
    let category = match reason {
        "operator_not_mapped" | "operator_mapping_ambiguous" | "operator_not_approved" => {
            SignInRefusal::UnmappedIdentity
        }
        "groups_overage" => SignInRefusal::GroupOverage,
        _ => SignInRefusal::UnverifiableIdentity,
    };
    console_audit::record_signin_refusal(&state.metrics, category, reason, Some(id));
    let mut response = proxy_sign_in_document(
        StatusCode::UNAUTHORIZED,
        &format!(
            r#"<h2>Sign-in failed</h2><p>Request ID <code>{id}</code></p><p><a href="/admin/login">Sign in again</a></p>"#
        ),
    );
    if let Ok(value) = HeaderValue::from_str(&id.to_string()) {
        response
            .headers_mut()
            .insert("x-munarium-request-id", value.clone());
        response.headers_mut().insert("x-request-id", value);
    }
    protect(response)
}

pub(super) async fn begin(
    state: &AppState,
    auth: &ProxySignIn,
    client: &Direct,
    page: &str,
) -> Response {
    let Some(pool) = state.pg_pool() else {
        return refuse(state, "attempt_store_unavailable");
    };
    let page = states::local_console_page(page.split('?').next().unwrap_or("/admin"));
    match console_oidc::new_attempt(
        pool,
        &state.fleet.environment(),
        client,
        &auth.verifier,
        &page,
    )
    .await
    {
        Ok((url, binding)) => {
            let mut response = Redirect::to(url.as_str()).into_response();
            append_cookie(
                &mut response,
                &cookie(state.console.settings.secure_cookie, &binding, 300),
            );
            protect(response)
        }
        Err(reason) => refuse(state, reason),
    }
}

pub(super) async fn callback(
    axum::extract::State(state): axum::extract::State<Arc<AppState>>,
    request: axum::extract::Request,
) -> Response {
    if request.method() != axum::http::Method::GET {
        return refuse(&state, "invalid_callback");
    }
    let result = complete(&state, request).await;
    match result {
        Ok(response) => protect(response),
        Err(reason) => refuse(&state, reason),
    }
}

async fn complete(
    state: &AppState,
    request: axum::extract::Request,
) -> Result<Response, &'static str> {
    let auth = state.console.proxy.as_ref().ok_or("wrong_registration")?;
    let client = auth.direct.as_ref().ok_or("wrong_registration")?;
    let pool = state.pg_pool().ok_or("attempt_store_unavailable")?;
    let settings = &state.console.settings;
    let binding =
        cookie_value(request.headers(), cookie_name(settings.secure_cookie)).unwrap_or_default();
    let (claims, page) = console_oidc::redeem(
        pool,
        &state.fleet.environment(),
        client,
        &auth.verifier,
        request.uri(),
        &binding,
    )
    .await?;
    let (tenant, mut operator) = crate::sign_in_settings::resolve(state, auth, &claims)
        .await
        .map_err(|e| e.code())?;
    operator.sign_in = SignInKind::Oidc;
    let id = sessions::new_session_id();
    let audit = state
        .console_audit
        .begin(
            &tenant,
            Some(&id),
            operator.sign_in,
            Some(&operator),
            ServerAction::SignIn,
        )
        .await
        .map_err(|_| "audit_unavailable")?;
    let identity = claims.mapping_inputs(&auth.verifier.audience);
    let Ok(SessionCreation::Created(handle)) =
        sessions::create_direct(state, &tenant, &operator, identity, id).await
    else {
        finish_signin(state, audit, Completion::Failed).await;
        return Err("session_unavailable");
    };
    if audit
        .finish(&state.console_audit, Completion::Ok)
        .await
        .is_err()
    {
        let _ = sessions::sign_out(state, &handle).await;
        return Err("audit_unavailable");
    }
    // A fresh same-site navigation sends the Strict session cookie even
    // when the identity provider returned from another site.
    let page = charts::esc(&states::local_console_page(&page));
    let mut response = proxy_sign_in_document(
        StatusCode::OK,
        &format!(r#"<h2>Signed in</h2><p><a href="{page}">Continue to the console</a></p>"#),
    );
    append_cookie(&mut response, &cookie(settings.secure_cookie, "", 0));
    append_cookie(&mut response, &settings.set_cookie(&handle));
    append_cookie(&mut response, &settings.clear_legacy_cookie());
    Ok(response)
}
