// SPDX-License-Identifier: Apache-2.0
//! Confluence connection settings shared by asset validation and the factory.

use std::time::Duration;

use uuid::Uuid;

use super::{DocumentConnector, DocumentSourceSpec};

pub enum Site<'a> {
    Cloud(Uuid),
    Classic(&'a str),
}

pub enum Space<'a> {
    Key(&'a str),
    Id(u64),
}

pub enum Authentication<'a> {
    ApiToken {
        email: &'a str,
        token: &'a str,
    },
    OAuth {
        client_id: &'a str,
        client_secret: &'a str,
        encryption_key: &'a str,
        initial_refresh_token: &'a str,
    },
}

pub struct Connection<'a> {
    pub site: Site<'a>,
    pub space: Space<'a>,
    pub identity: &'a str,
    pub auth: Authentication<'a>,
    pub full_scan_interval: Duration,
}

#[derive(Debug, Clone, Copy, thiserror::Error)]
pub enum ConnectionError {
    #[error(
        "check the authentication mode, site, space, identity and supported Confluence fields"
    )]
    Invalid,
    #[error("provide all credential references for the selected Confluence authentication mode")]
    MissingReference,
    #[error("allow the exact Confluence API hostname and, for OAuth, auth.atlassian.com")]
    Egress,
}

impl<'a> Connection<'a> {
    pub fn parse(spec: &'a DocumentSourceSpec) -> Result<Self, ConnectionError> {
        use ConnectionError::{Egress, Invalid, MissingReference};

        if spec.connector != DocumentConnector::Confluence {
            return Err(Invalid);
        }
        let settings = &spec.connection.settings;
        let credentials = &spec.connection.credential_refs;
        let required = |key| settings.get(key).map(String::as_str).ok_or(Invalid);
        let reference = |key| {
            credentials
                .get(key)
                .map(String::as_str)
                .ok_or(MissingReference)
        };
        let oauth = match required("authMode")? {
            "oauth" => true,
            "apiToken" => false,
            _ => return Err(Invalid),
        };
        if settings.keys().any(|key| {
            !(matches!(
                key.as_str(),
                "authMode"
                    | "cloudId"
                    | "hostname"
                    | "spaceKey"
                    | "spaceId"
                    | "identity"
                    | "fullScanIntervalSeconds"
            ) || oauth && key == "clientId")
        }) {
            return Err(Invalid);
        }
        let allowed_credentials: &[&str] = if oauth {
            &["clientSecret", "encryptionKey", "initialRefreshToken"]
        } else {
            &["email", "token"]
        };
        if credentials
            .keys()
            .any(|key| !allowed_credentials.contains(&key.as_str()))
        {
            return Err(Invalid);
        }
        let (site, api_host) = match (settings.get("cloudId"), settings.get("hostname")) {
            (Some(id), None) => {
                let id: Uuid = id.parse().map_err(|_| Invalid)?;
                if id.is_nil() {
                    return Err(Invalid);
                }
                (Site::Cloud(id), "api.atlassian.com")
            }
            (None, Some(host)) if !oauth => {
                let label = host.strip_suffix(".atlassian.net").ok_or(Invalid)?;
                if !safe_key(label) || label.contains(['_', '~']) {
                    return Err(Invalid);
                }
                (Site::Classic(host), host.as_str())
            }
            _ => return Err(Invalid),
        };
        let space = match (settings.get("spaceKey"), settings.get("spaceId")) {
            (Some(key), None) if safe_key(key) => Space::Key(key),
            (None, Some(id)) => {
                let id: i64 = id.parse().map_err(|_| Invalid)?;
                Space::Id(u64::try_from(id).ok().filter(|id| *id > 0).ok_or(Invalid)?)
            }
            _ => return Err(Invalid),
        };
        let full_scan_interval = match settings.get("fullScanIntervalSeconds") {
            Some(value) => Duration::from_secs(value.parse().map_err(|_| Invalid)?),
            None => Duration::from_secs(24 * 60 * 60),
        };
        let identity = required("identity")?;
        if !safe_key(identity) {
            return Err(Invalid);
        }
        let auth = if oauth {
            let client_id = required("clientId")?;
            if !safe_key(client_id) || client_id.contains('~') {
                return Err(Invalid);
            }
            let client_secret = reference("clientSecret")?;
            let encryption_key = reference("encryptionKey")?;
            if encryption_key.contains(':') {
                return Err(Invalid);
            }
            Authentication::OAuth {
                client_id,
                client_secret,
                encryption_key,
                initial_refresh_token: reference("initialRefreshToken")?,
            }
        } else {
            Authentication::ApiToken {
                email: reference("email")?,
                token: reference("token")?,
            }
        };
        let allowed = |name| {
            spec.egress
                .allow_hosts
                .iter()
                .any(|host| host.eq_ignore_ascii_case(name))
        };
        if !allowed(api_host) || oauth && !allowed("auth.atlassian.com") {
            return Err(Egress);
        }
        Ok(Self {
            site,
            space,
            identity,
            auth,
            full_scan_interval,
        })
    }
}

fn safe_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 128
        && key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'~'))
}
