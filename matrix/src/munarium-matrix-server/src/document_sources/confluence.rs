// SPDX-License-Identifier: Apache-2.0

use std::sync::Arc;

use munarium_matrix_docsource::{DocError, DocumentSource, Result};
use munarium_matrix_docsource_confluence::{
    Authentication, Config, Confluence, SecretRef, Site, SpaceSelector,
};
use munarium_matrix_store::{registry::confluence_grant_id, MatrixStore};
use munarium_matrix_types::{
    document_sources::confluence::{self, Connection, ConnectionError},
    Asset, DocumentSourceDoc,
};

use super::{confluence_oauth::PostgresRefreshStore, DocumentConnectorFactory};

pub(super) struct ConfluenceFactory;

#[async_trait::async_trait]
impl DocumentConnectorFactory for ConfluenceFactory {
    async fn open(&self, asset: &DocumentSourceDoc) -> Result<Box<dyn DocumentSource>> {
        Ok(Box::new(from_asset(asset, None)?))
    }

    async fn open_for_tenant(
        &self,
        asset: &DocumentSourceDoc,
        tenant: &str,
        store: &MatrixStore,
    ) -> Result<Box<dyn DocumentSource>> {
        Ok(Box::new(from_asset(asset, Some((tenant, store)))?))
    }
}

fn from_asset(
    asset: &DocumentSourceDoc,
    database: Option<(&str, &MatrixStore)>,
) -> Result<Confluence> {
    let connection = Connection::parse(&asset.spec).map_err(|error| match error {
        ConnectionError::Invalid => DocError::Invalid,
        ConnectionError::MissingReference => DocError::Denied,
        ConnectionError::Egress => DocError::OutOfScope,
    })?;
    if !Asset::DocumentSource(Box::new(asset.clone()))
        .validate()
        .is_empty()
    {
        return Err(DocError::Invalid);
    }
    let site = match connection.site {
        confluence::Site::Cloud(id) => Site::Cloud(id),
        confluence::Site::Classic(host) => Site::Classic(host.into()),
    };
    let space = match connection.space {
        confluence::Space::Key(key) => SpaceSelector::Key(key.into()),
        confluence::Space::Id(id) => SpaceSelector::Id(id),
    };
    let auth = match connection.auth {
        confluence::Authentication::ApiToken { email, token } => Authentication::ApiToken {
            email: secret_ref(email),
            token: secret_ref(token),
        },
        confluence::Authentication::OAuth {
            client_id,
            client_secret,
            encryption_key,
            initial_refresh_token,
        } => {
            let grant_id = confluence_grant_id(asset).ok_or(DocError::Invalid)?;
            let (tenant, store) = database.ok_or(DocError::Unavailable)?;
            Authentication::OAuth {
                client_id: client_id.into(),
                client_secret: secret_ref(client_secret),
                refresh_tokens: Arc::new(PostgresRefreshStore {
                    pool: store.pool().clone(),
                    tenant: tenant.into(),
                    asset_name: asset.metadata.name.clone(),
                    asset_version: asset
                        .metadata
                        .version
                        .try_into()
                        .map_err(|_| DocError::Invalid)?,
                    grant_id,
                    key_id: encryption_key.into(),
                    initial_ref: secret_ref(initial_refresh_token),
                }),
            }
        }
    };
    Confluence::new(Config {
        site,
        space,
        credential_identity: connection.identity.into(),
        allow_hosts: asset.spec.egress.allow_hosts.clone(),
        auth,
        full_scan_interval: connection.full_scan_interval,
        retry: Default::default(),
    })
}

// References have passed the shared asset validation above.
fn secret_ref(reference: &str) -> SecretRef {
    if let Some(path) = reference.strip_prefix("file:") {
        SecretRef::File(path.into())
    } else if let Some(name) = reference.strip_prefix("env:") {
        SecretRef::Env(name.into())
    } else {
        SecretRef::Env(format!(
            "MUNARIUM_MATRIX_SECRET_{}",
            reference.to_ascii_uppercase().replace('-', "_")
        ))
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use munarium_matrix_types::{document_sources::DocumentConnector, parse_asset};

    pub(in crate::document_sources) const ASSET: &str = r#"
apiVersion: munarium.ioka.io/v1
kind: DocumentSource
metadata: {name: articles, version: 1}
spec:
  connector: confluence
  connection:
    settings:
      authMode: oauth
      cloudId: 590f8f82-c617-4644-a186-b23546194053
      clientId: sample-app
      identity: sample-grant
      spaceId: "42"
      fullScanIntervalSeconds: "60"
    credentialRefs:
      clientSecret: CONF_CLIENT
      encryptionKey: CONF_KEY
      initialRefreshToken: CONF_INITIAL
  egress: {allowHosts: [api.atlassian.com, auth.atlassian.com, example.atlassian.net]}
  scope: {id: "confluence:example:42", mediaTypes: [text/markdown]}
  maxBytes: 1024
  serverTargets:
    readers: {label: articles, pathPrefix: kb/readers, principal: docs-loader, credentialRef: CONF_INGEST}
  aclMapping: {"group:example-readers": readers}
  unmapped: skip
"#;

    fn oauth() -> DocumentSourceDoc {
        let Asset::DocumentSource(asset) = parse_asset(ASSET).unwrap() else {
            unreachable!();
        };
        *asset
    }

    fn api_token() -> DocumentSourceDoc {
        let mut asset = oauth();
        let connection = &mut asset.spec.connection;
        connection
            .settings
            .insert("authMode".into(), "apiToken".into());
        connection.settings.remove("clientId");
        connection.credential_refs = [
            ("email".into(), "CONF_EMAIL".into()),
            ("token".into(), "file:/run/secrets/conf_api".into()),
        ]
        .into();
        asset
    }

    #[tokio::test]
    async fn stock_factory_opens_api_tokens_without_a_database() {
        let registry = super::super::DocumentConnectorRegistry::builtins();
        let factory = registry.factory(DocumentConnector::Confluence).unwrap();
        let mut asset = api_token();
        assert_eq!(factory.open(&asset).await.unwrap().kind(), "confluence");
        let settings = &mut asset.spec.connection.settings;
        settings.remove("cloudId");
        settings.remove("spaceId");
        settings.insert("hostname".into(), "example.atlassian.net".into());
        settings.insert("spaceKey".into(), "DOCS".into());
        assert_eq!(factory.open(&asset).await.unwrap().kind(), "confluence");
    }

    #[tokio::test]
    async fn oauth_uses_database_context_and_validates_egress() {
        let database = MatrixStore::disconnected_for_tests();
        let mut asset = oauth();
        assert_eq!(from_asset(&asset, None).unwrap_err(), DocError::Unavailable);
        assert!(from_asset(&asset, Some(("tenant", &database))).is_ok());
        asset
            .spec
            .egress
            .allow_hosts
            .retain(|host| host != "auth.atlassian.com");
        assert_eq!(
            from_asset(&asset, Some(("tenant", &database))).unwrap_err(),
            DocError::OutOfScope
        );
    }

    #[test]
    fn rejects_unknown_fields_and_mixed_modes() {
        for (mut asset, field, value) in [
            (oauth(), "spaceID", "typo"),
            (oauth(), "spaceKey", "DOCS"),
            (oauth(), "hostname", "example.atlassian.net"),
            (api_token(), "clientId", "sample-app"),
            (api_token(), "fullScanIntervalSeconds", "-1"),
        ] {
            asset
                .spec
                .connection
                .settings
                .insert(field.into(), value.into());
            assert_eq!(from_asset(&asset, None).unwrap_err(), DocError::Invalid);
        }
        for (mut asset, reference) in [
            (oauth(), "clientSECRET"),
            (oauth(), "email"),
            (api_token(), "initialRefreshToken"),
        ] {
            asset
                .spec
                .connection
                .credential_refs
                .insert(reference.into(), "CONF_OTHER".into());
            assert_eq!(from_asset(&asset, None).unwrap_err(), DocError::Invalid);
        }
    }

    #[test]
    fn denies_each_missing_reference_and_requires_a_named_key() {
        for (asset, references) in [
            (api_token(), &["email", "token"][..]),
            (
                oauth(),
                &["clientSecret", "initialRefreshToken", "encryptionKey"][..],
            ),
        ] {
            for reference in references {
                let mut asset = asset.clone();
                asset.spec.connection.credential_refs.remove(*reference);
                assert_eq!(from_asset(&asset, None).unwrap_err(), DocError::Denied);
            }
        }
        let mut asset = oauth();
        asset
            .spec
            .connection
            .credential_refs
            .insert("encryptionKey".into(), "env:CONF_KEY".into());
        assert_eq!(from_asset(&asset, None).unwrap_err(), DocError::Invalid);
    }
}
