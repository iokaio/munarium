// SPDX-License-Identifier: Apache-2.0
use super::*;
use munarium_store_objects::{move_target::MARKER, AzureAuth, AzureConfig, GcsConfig, S3Config};

pub(super) struct Request {
    pub copy: bool,
    pub id: Uuid,
    pub jobs: usize,
    pub memory: u64,
    pub rate: u64,
}

impl Request {
    pub fn parse(args: &[String]) -> Option<Self> {
        let (mode, args) = args.split_first()?;
        let copy = match mode.as_str() {
            "copy" => true,
            "verify" => false,
            _ => return None,
        };
        let mut f = crate::replica_fleet::flags(args).ok()?;
        if f.remove("isolated")? != "yes" {
            return None;
        }
        let req = Self {
            copy,
            id: f.remove("move")?.parse().ok()?,
            jobs: f.remove("parallelism")?.parse().ok()?,
            memory: f.remove("memory-bytes")?.parse().ok()?,
            rate: f.remove("bytes-per-second")?.parse().ok()?,
        };
        (f.is_empty() && req.jobs > 0 && req.memory > 0 && req.rate > 0 && !req.id.is_nil())
            .then_some(req)
    }
}

fn required(name: &'static str) -> Result<String> {
    std::env::var(name)
        .ok()
        .filter(|s| !s.is_empty() && s.trim() == s)
        .ok_or(name)
}
fn secret(name: &'static str) -> Result<Option<String>> {
    if std::env::var_os(name).is_none() {
        return Ok(None);
    }
    crate::config::resolve_secret(&required(name)?)
        .map(Some)
        .map_err(|_| name)
}

pub(super) async fn source(pool: &PgPool) -> Result<(Arc<dyn SourceStore>, String)> {
    match required("MUNARIUM_SOURCE_STORE")?.as_str() {
        "pg" => Ok((
            Arc::new(munarium_store_pg::PgSourceStore::new(pool.clone())),
            "pg".into(),
        )),
        "file" => {
            let root = std::fs::canonicalize(required("MUNARIUM_FILE_ROOT")?)
                .map_err(|_| "source root unavailable")?;
            crate::replica_fleet::mount::require(pool, &root, 0).await?;
            if !matches!(root.join(MARKER).try_exists(), Ok(false)) {
                return Err("source root contains a destination marker or is unreadable");
            }
            let path = root.to_str().ok_or("non-UTF-8 root")?;
            let store = ObjectSourceStore::local(path).map_err(|_| "source store unavailable")?;
            Ok((Arc::new(store), format!("file:{:x}", Sha256::digest(path))))
        }
        _ => Err("expected pg or file originals"),
    }
}

pub(super) fn target() -> Result<(ObjectSourceStore, String)> {
    let bucket = required(crate::settings::MOVE_BUCKET.name)?;
    let endpoint = || required(crate::settings::MOVE_ENDPOINT.name);
    let (store, identity) = match required(crate::settings::MOVE_STORE.name)?.as_str() {
        "s3" => {
            let endpoint = endpoint()?;
            let region = required(crate::settings::MOVE_REGION.name)?;
            let identity = format!("s3\0{endpoint}\0{region}\0{bucket}");
            let access_key_id = std::env::var(crate::settings::MOVE_ACCESS_KEY_ID.name).ok();
            let secret_access_key = secret(crate::settings::MOVE_SECRET_KEY_REF.name)?;
            (
                ObjectSourceStore::s3(S3Config {
                    bucket,
                    endpoint: Some(endpoint),
                    region,
                    force_path_style: true,
                    access_key_id,
                    secret_access_key,
                }),
                identity,
            )
        }
        "az" => {
            let endpoint = endpoint()?;
            let account = required(crate::settings::MOVE_ACCOUNT.name)?;
            let identity = format!("az\0{endpoint}\0{account}\0{bucket}");
            let auth = match secret(crate::settings::MOVE_SAS_REF.name)? {
                Some(token) => AzureAuth::Sas { token },
                None => AzureAuth::ManagedIdentity {
                    client_id: std::env::var(crate::settings::MOVE_CLIENT_ID.name).ok(),
                },
            };
            (
                ObjectSourceStore::azure(AzureConfig {
                    account,
                    container: bucket,
                    auth,
                    endpoint: Some(endpoint),
                }),
                identity,
            )
        }
        "gcs" => {
            let identity = format!("gcs\0{bucket}");
            (
                ObjectSourceStore::gcs(GcsConfig {
                    bucket,
                    service_account_json: secret(crate::settings::MOVE_CREDENTIALS_REF.name)?,
                }),
                identity,
            )
        }
        _ => return Err("expected s3, az or gcs target"),
    };
    Ok((
        store.map_err(|_| "cannot open destination")?,
        format!("{:x}", Sha256::digest(identity)),
    ))
}
