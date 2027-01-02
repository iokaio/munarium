// SPDX-License-Identifier: Apache-2.0
//! Session projection. No raw response body or error detail is written.
use super::Result;
use crate::server_api::{Operation, ServerApiClient as Api};
use munarium_evaluation::{
    logical_calls,
    turn::{Session, REFUSED},
};
use reqwest::blocking::Client;
use serde_json::{json, Value};
use std::io::Read;

pub(super) struct Server {
    http: Client,
    base: reqwest::Url,
}

impl Server {
    pub fn plan(&self, book: &str) -> Result<u64> {
        let info = self.request(Api::get_runbook_info(book), None)?;
        if info["runbook_ref"] != book || info["status"] == "removed" {
            return Err("runbook version changed".into());
        }
        if info["has_completion"] != true {
            return Err("expected an available completing runbook at the named version".into());
        }
        Ok(logical_calls(&info))
    }

    pub fn new() -> Result<Self> {
        let base = reqwest::Url::parse(&crate::base()).map_err(|_| "invalid Server URL")?;
        if !matches!(base.scheme(), "http" | "https")
            || !base.username().is_empty()
            || base.password().is_some()
            || base.query().is_some()
            || base.fragment().is_some()
        {
            return Err("expected Server base URL without credentials, query or fragment".into());
        }
        let http = crate::http_builder(crate::ca_bundle_setting().as_deref())?
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .build()
            .map_err(|_| "cannot build HTTP client")?;
        Ok(Self { http, base })
    }

    fn request(&self, operation: Operation<'_>, body: Option<Value>) -> Result<Value> {
        let url = operation
            .url(self.base.clone())
            .map_err(|_| "invalid Server URL")?;
        let req = self.http.request(operation.method, url);
        let req = match body {
            Some(v) if !v.is_null() => req.json(&v),
            _ => req,
        };
        let response = crate::auth(req).send().map_err(|_| "transport error")?;
        let status = response.status();
        if !status.is_success() && status.as_u16() != 424 {
            return Err(format!("HTTP {}", status.as_u16()));
        }
        let mut bytes = Vec::new();
        const MAX: u64 = 16 * 1024 * 1024;
        response
            .take(MAX + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| "transport error")?;
        if bytes.len() as u64 > MAX {
            return Err("oversized response".into());
        }
        let value = super::parse(&bytes).map_err(|_| "invalid Server response")?;
        super::input::check_credential(&value)?;
        if status.as_u16() == 424 {
            if value["type"]
                .as_str()
                .is_some_and(|s| s.ends_with("/statement-support-refused"))
            {
                return Err(REFUSED.into());
            }
            return Err("HTTP 424".into());
        }
        Ok(value)
    }

    pub fn session(&self, book: &str) -> Result<Session> {
        let v = self.request(Api::create_session(book), Some(Value::Null))?;
        Session::open(book, &v)
    }

    pub fn pins(&self, book: &str, session: &Session) -> Result<Value> {
        let version = self.request(Api::version_info(), None)?;
        let info = self.request(Api::get_runbook_info(book), None)?;
        session.pins(&version, &info)
    }

    pub fn turn(&self, session: &Session, query: &str) -> Result<Value> {
        let result = self.request(
            Api::turn(&session.id),
            Some(json!({"query":query,"complete":true,"decline_certified":true})),
        );
        if result
            .as_ref()
            .is_ok_and(|v| !v["completion"]["certification"].is_null())
        {
            return Err("certified answer is not a model result".into());
        }
        if matches!(&result, Err(e) if e == REFUSED) {
            // A refusal is persisted but the 424 response itself has no receipt.
            let Ok(history) = self.request(Api::get_session(&session.id), None) else {
                return result;
            };
            if let Some(turn) = session.refused_turn(&history, query) {
                return Ok(turn);
            }
        }
        result
    }
}
