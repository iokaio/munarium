// SPDX-License-Identifier: Apache-2.0

use std::process::Command;

use base64::{engine::general_purpose::STANDARD, Engine};
use object_store::{
    aws::{AwsAuthorizer, AwsCredential},
    ClientOptions, ObjectStoreExt,
};
use ring::{
    hmac,
    rand::{SecureRandom, SystemRandom},
};

use super::*;

const AZURITE: &str = "mcr.microsoft.com/azure-storage/azurite@sha256:647c63a91102a9d8e8000aab803436e1fc85fbb285e7ce830a82ee5d6661cf37";
const MINIO: &str = "docker.io/bitnamilegacy/minio@sha256:953d489a81cc4de7975f90e07202189c4325da39b0b92470b6a13c7ea99e36cd";
const FAKE_GCS: &str = "docker.io/fsouza/fake-gcs-server@sha256:3730da0e31f7e5186a90ec4899dc2c336104e7599df400411392ef17e684c31f";
const AZ_ACCOUNT: &str = "matrixfixture";
const DATA: &[u8] = b"connector fixture\n";

struct Container(String);

impl Container {
    fn start(
        label: &str,
        image: &str,
        port: u16,
        environment: &[String],
        arguments: &[&str],
    ) -> Option<(Self, Url)> {
        let engine = Command::new("docker")
            .args(["version", "--format", "{{.Server.Version}}"])
            .output();
        if !engine.is_ok_and(|output| output.status.success()) {
            eprintln!("SKIPPED: {label} requires an available Docker engine");
            return None;
        }
        let random = random::<8>();
        let name = format!("cv-objstore-{label}-{}", hex::encode(random));
        let port_arg = format!("127.0.0.1::{port}");
        let mut command = Command::new("docker");
        command.args([
            "run",
            "--rm",
            "--detach",
            "--name",
            &name,
            "--publish",
            &port_arg,
        ]);
        for value in environment {
            command.args(["--env", value]);
        }
        let output = command
            .arg(image)
            .args(arguments)
            .output()
            .expect("launch Docker CLI");
        assert!(
            output.status.success(),
            "could not start {label} from its pinned image"
        );
        let container = Self(name);
        let output = Command::new("docker")
            .args(["port", &container.0, &format!("{port}/tcp")])
            .output()
            .expect("inspect loopback port");
        assert!(output.status.success());
        let binding = std::str::from_utf8(&output.stdout).unwrap().trim();
        assert!(binding.starts_with("127.0.0.1:"));
        let endpoint = auth::url(&format!("http://{binding}")).unwrap();
        eprintln!("Started {label} container {}", container.0);
        Some((container, endpoint))
    }
}

impl Drop for Container {
    fn drop(&mut self) {
        let stopped = Command::new("docker")
            .args(["stop", "--time", "3", &self.0])
            .output();
        let inspected = Command::new("docker")
            .args(["container", "inspect", &self.0])
            .output();
        if stopped.is_ok_and(|output| output.status.success())
            && inspected.is_ok_and(|output| !output.status.success())
        {
            eprintln!("Removed container {}", self.0);
        } else {
            eprintln!("Check cleanup of container {}", self.0);
        }
    }
}

fn random<const N: usize>() -> [u8; N] {
    let mut bytes = [0; N];
    SystemRandom::new()
        .fill(&mut bytes)
        .expect("random fixture credentials");
    bytes
}

fn client() -> reqwest::Client {
    let _ = rustls::crypto::ring::default_provider().install_default();
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .timeout(Duration::from_secs(2))
        .build()
        .unwrap()
}

async fn ready(client: &reqwest::Client, endpoint: &Url, is_ready: impl Fn(StatusCode) -> bool) {
    for _ in 0..80 {
        if client
            .get(endpoint.clone())
            .send()
            .await
            .is_ok_and(|response| is_ready(response.status()))
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    panic!("emulator did not start its HTTP service");
}

fn accepts_writes(status: StatusCode) -> bool {
    status == StatusCode::OK
}

#[tokio::test]
async fn waits_for_a_healthy_write_probe() {
    let fake = FakeHttp::start([
        ScriptedResponse::new(StatusCode::SERVICE_UNAVAILABLE, ""),
        ScriptedResponse::new(StatusCode::OK, ""),
    ])
    .await;
    let probe = fake.base_url.join("minio/health/cluster").unwrap();
    ready(&client(), &probe, accepts_writes).await;
    let calls = fake.requests();
    assert_eq!(calls.len(), 2);
    assert!(calls.iter().all(|call| {
        call.method == Method::GET && call.path_and_query == "/minio/health/cluster"
    }));
}

fn connector(kind: Kind, data: Url, factory: Box<OpenStore>) -> ObjectDocumentSource {
    ObjectDocumentSource::open(
        kind,
        data,
        AuthRoute::None,
        "emulator-fixture".into(),
        PREFIX.into(),
        vec!["127.0.0.1".into()],
        "emulator-class".into(),
        factory,
    )
    .unwrap()
}

async fn verify_read(source: &ObjectDocumentSource) -> Cursor {
    let listing = source
        .list_page(None, LIMITS, &mut KnownItems::default())
        .await
        .unwrap();
    let pass = listing.enumeration.unwrap();
    assert!(pass.first && pass.complete);
    let item = upsert(&listing.page);
    assert_eq!(item.path.as_str(), "report.txt");
    let fetched = source.fetch(item, LIMITS).await.unwrap();
    assert_eq!(fetched.bytes, DATA);
    listing.page.next_cursor.unwrap()
}

async fn verify_absent_from_snapshot(source: &ObjectDocumentSource, checkpoint: &Cursor) {
    let listing = source
        .list_page(Some(checkpoint), LIMITS, &mut KnownItems::default())
        .await
        .unwrap();
    let pass = listing.enumeration.unwrap();
    assert!(pass.first && pass.complete && pass.seen.is_empty());
    let page = listing.page;
    assert!(page.changes.is_empty());
    assert!(page.skipped.is_empty());
    assert!(!page.more);
}

#[tokio::test]
#[ignore = "opt-in Docker emulator"]
async fn azurite() {
    let key = random::<64>();
    let encoded = STANDARD.encode(key);
    let Some((_container, endpoint)) = Container::start(
        "azurite",
        AZURITE,
        10000,
        &[format!("AZURITE_ACCOUNTS={AZ_ACCOUNT}:{encoded}")],
        &[
            "azurite-blob",
            "--blobHost",
            "0.0.0.0",
            "--location",
            "/tmp",
            "--skipApiVersionCheck",
        ],
    ) else {
        return;
    };
    let client = client();
    ready(&client, &endpoint, |status| !status.is_server_error()).await;
    let account = endpoint.join(AZ_ACCOUNT).unwrap();
    let data = endpoint.join(&format!("{AZ_ACCOUNT}/{BUCKET}")).unwrap();
    let mut create = data.clone();
    create.set_query(Some("restype=container"));
    let date = httpdate::fmt_http_date(std::time::SystemTime::now());
    let version = "2023-11-03";
    let mut signed = vec![String::from("PUT")];
    signed.extend(std::iter::repeat_n(String::new(), 11));
    signed.extend([
        format!("x-ms-date:{date}"),
        format!("x-ms-version:{version}"),
        format!("/{AZ_ACCOUNT}{}", data.path()),
        "restype:container".into(),
    ]);
    let signature = STANDARD.encode(hmac::sign(
        &hmac::Key::new(hmac::HMAC_SHA256, &key),
        signed.join("\n").as_bytes(),
    ));
    let response = client
        .put(create)
        .header("x-ms-date", date)
        .header("x-ms-version", version)
        .header(
            header::AUTHORIZATION,
            format!("SharedKey {AZ_ACCOUNT}:{signature}"),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    let builder = MicrosoftAzureBuilder::new()
        .with_account(AZ_ACCOUNT)
        .with_access_key(encoded)
        .with_container_name(BUCKET)
        .with_endpoint(account.to_string())
        .with_client_options(ClientOptions::new().with_allow_http(true));
    let writer = builder.clone().build().unwrap();
    let key = Path::from(format!("{PREFIX}report.txt"));
    writer.put(&key, DATA.into()).await.unwrap();
    let reader = connector(
        Kind::AzBlob,
        data,
        Box::new(move |wire| Ok(Arc::new(builder.clone().with_http_connector(wire).build()?))),
    );
    let checkpoint = verify_read(&reader).await;
    writer.delete(&key).await.unwrap();
    verify_absent_from_snapshot(&reader, &checkpoint).await;
}

#[tokio::test]
#[ignore = "opt-in Docker emulator"]
async fn minio() {
    let signer = AwsCredential {
        key_id: hex::encode(random::<10>()),
        secret_key: hex::encode(random::<24>()),
        token: None,
    };
    let Some((_container, endpoint)) = Container::start(
        "minio",
        MINIO,
        9000,
        &[
            format!("MINIO_ROOT_USER={}", signer.key_id),
            format!("MINIO_ROOT_PASSWORD={}", signer.secret_key),
            "MINIO_SKIP_CLIENT=yes".into(),
        ],
        &[],
    ) else {
        return;
    };
    let client = client();
    let probe = endpoint.join("minio/health/cluster").unwrap();
    ready(&client, &probe, accepts_writes).await;
    let data = endpoint.join(BUCKET).unwrap();
    let mut create = http::Request::put(data.as_str())
        .body(object_store::client::HttpRequestBody::empty())
        .unwrap();
    AwsAuthorizer::new(&signer, "s3", "us-east-1")
        .try_authorize(&mut create, None)
        .unwrap();
    let response = client
        .put(data.clone())
        .headers(create.headers().clone())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let builder = AmazonS3Builder::new()
        .with_bucket_name(BUCKET)
        .with_region("us-east-1")
        .with_access_key_id(&signer.key_id)
        .with_secret_access_key(&signer.secret_key)
        .with_endpoint(endpoint.as_str().trim_end_matches('/'))
        .with_allow_http(true);
    let writer = builder.clone().build().unwrap();
    let key = Path::from(format!("{PREFIX}report.txt"));
    writer.put(&key, DATA.into()).await.unwrap();
    let reader = connector(
        Kind::S3,
        data,
        Box::new(move |wire| Ok(Arc::new(builder.clone().with_http_connector(wire).build()?))),
    );
    let checkpoint = verify_read(&reader).await;
    writer.delete(&key).await.unwrap();
    verify_absent_from_snapshot(&reader, &checkpoint).await;
}

#[tokio::test]
#[ignore = "opt-in Docker emulator"]
async fn fake_gcs_server() {
    let Some((_container, endpoint)) = Container::start(
        "fake-gcs",
        FAKE_GCS,
        4443,
        &[],
        &["-scheme", "http", "-public-host", "127.0.0.1"],
    ) else {
        return;
    };
    let client = client();
    ready(&client, &endpoint, |status| !status.is_server_error()).await;
    let create = endpoint
        .join("storage/v1/b?project=matrix-fixture")
        .unwrap();
    let response = client
        .post(create)
        .header(header::CONTENT_TYPE, "application/json")
        .body(format!("{{\"name\":\"{BUCKET}\"}}"))
        .send()
        .await
        .unwrap();
    assert!(response.status().is_success());
    let mut upload = endpoint
        .join(&format!("upload/storage/v1/b/{BUCKET}/o"))
        .unwrap();
    upload
        .query_pairs_mut()
        .append_pair("uploadType", "media")
        .append_pair("name", &format!("{PREFIX}report.txt"));
    let response = client
        .post(upload)
        .header(header::CONTENT_TYPE, "text/plain")
        .body(DATA)
        .send()
        .await
        .unwrap();
    assert!(response.status().is_success());
    let seeded: serde_json::Value =
        serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
    let builder = GoogleCloudStorageBuilder::new()
        .with_bucket_name(BUCKET)
        .with_base_url(endpoint.as_str().trim_end_matches('/'))
        .with_skip_signature(true)
        .with_credentials(Arc::new(
            object_store::client::StaticCredentialProvider::new(object_store::gcp::GcpCredential {
                bearer: String::new(),
            }),
        ));
    let reader = connector(
        Kind::Gcs,
        endpoint.join(BUCKET).unwrap(),
        Box::new(move |wire| Ok(Arc::new(builder.clone().with_http_connector(wire).build()?))),
    );
    // This emulator's XML ListBucketResult omits IsTruncated. Production
    // requires that field before it can declare a scan complete.
    assert_eq!(
        reader
            .list_page(None, LIMITS, &mut KnownItems::default())
            .await,
        Err(DocError::Invalid)
    );
    let item = DocumentRef {
        id: "report.txt".into(),
        scope: reader.scope.clone(),
        path: LogicalPath::new("report.txt").unwrap(),
        version: seeded["generation"].as_str().unwrap().to_owned(),
        size: Some(DATA.len() as u64),
        media_type: "text/plain".into(),
        modified_at: Utc::now(),
        read_principals: Vec::new(),
        export_media_type: None,
    };
    assert_eq!(reader.fetch(&item, LIMITS).await.unwrap().bytes, DATA);
    let mut delete = endpoint.join(&format!("storage/v1/b/{BUCKET}/o/")).unwrap();
    delete
        .path_segments_mut()
        .unwrap()
        .pop_if_empty()
        .push(&format!("{PREFIX}report.txt"));
    assert!(client
        .delete(delete)
        .send()
        .await
        .unwrap()
        .status()
        .is_success());
    assert_eq!(
        reader.fetch(&item, LIMITS).await,
        Err(DocError::VersionChanged)
    );
}
