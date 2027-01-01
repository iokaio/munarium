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

pub(super) fn source(pool: &PgPool) -> Result<(Arc<dyn SourceStore>, String)> {
    match required("MUNARIUM_SOURCE_STORE")?.as_str() {
        "pg" => Ok((
            Arc::new(munarium_store_pg::PgSourceStore::new(pool.clone())),
            "pg".into(),
        )),
        "file" => {
            let root = std::fs::canonicalize(required("MUNARIUM_FILE_ROOT")?)
                .map_err(|_| "source root unavailable")?;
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
    let bucket = required("MUNARIUM_MOVE_BUCKET")?;
    let endpoint = || required("MUNARIUM_MOVE_ENDPOINT");
    let (store, identity) = match required("MUNARIUM_MOVE_STORE")?.as_str() {
        "s3" => {
            let endpoint = endpoint()?;
            let region = required("MUNARIUM_MOVE_REGION")?;
            let identity = format!("s3\0{endpoint}\0{region}\0{bucket}");
            let access_key_id = std::env::var("MUNARIUM_MOVE_ACCESS_KEY_ID").ok();
            let secret_access_key = secret("MUNARIUM_MOVE_SECRET_KEY_REF")?;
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
            let account = required("MUNARIUM_MOVE_ACCOUNT")?;
            let identity = format!("az\0{endpoint}\0{account}\0{bucket}");
            let auth = match secret("MUNARIUM_MOVE_SAS_REF")? {
                Some(token) => AzureAuth::Sas { token },
                None => AzureAuth::ManagedIdentity {
                    client_id: std::env::var("MUNARIUM_MOVE_CLIENT_ID").ok(),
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
                    service_account_json: secret("MUNARIUM_MOVE_CREDENTIALS_REF")?,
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
