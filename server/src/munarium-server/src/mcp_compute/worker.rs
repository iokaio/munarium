// SPDX-License-Identifier: Apache-2.0
//! The private worker protocol. No caller credentials or storage access.
mod calendar;
use super::{contract::OUTPUT_BYTES, Connection};
use munarium_compute_wire::{
    self as wire,
    v1::{self, compute_client::ComputeClient},
};
use munarium_core::evidence::EvidenceManifest;
use std::time::Duration;
use tonic::transport::Channel;

pub(super) fn columns(m: &EvidenceManifest) -> Vec<v1::Column> {
    m.schema
        .columns
        .iter()
        .map(|c| v1::Column {
            name: c.name.clone(),
            nullable: c.nullable,
        })
        .collect()
}
pub(super) fn columns_fit(m: &EvidenceManifest) -> bool {
    if m.schema.columns.len() > wire::MAX_COLUMNS {
        return false;
    }
    let meta = v1::Open {
        date_columns: Vec::new(),
        protocol_version: wire::PROTOCOL_VERSION,
        run_id: "0".repeat(36),
        profile: wire::STANDARD.into(),
        artifact_sha256: vec![0; 32],
        program_sha256: vec![0; 32],
        table_bytes: m.bytes_len as u64,
        program_bytes: crate::mcp_tools::COMPUTE_PROGRAM_BYTES as u64,
        expected_rows: m.identity.rows.map(|n| n as u64),
        columns: columns(m),
        output_bytes: OUTPUT_BYTES as u64,
        deadline_ms: 15_000,
    };
    wire::validate_columns(&meta).is_ok()
}

#[derive(PartialEq, Eq)]
enum ConnectFailure {
    Closed,
    Permanent,
}

// Tonic wraps the TCP/TLS error. Inspect its typed causes rather than
// matching platform-specific messages or logging any worker text.
fn classify(error: &(dyn std::error::Error + 'static)) -> ConnectFailure {
    use std::io::ErrorKind;
    let mut cause = Some(error);
    while let Some(e) = cause {
        if e.is::<tokio_rustls::rustls::Error>() {
            return ConnectFailure::Permanent;
        }
        // Tonic maps HTTP/2 NO_ERROR to Internal even when a worker is
        // draining its connections. Retry only the closed stream here.
        let http2 = e.downcast_ref::<h2::Error>();
        if http2.is_some_and(|err| err.reason() == Some(h2::Reason::NO_ERROR)) {
            return ConnectFailure::Closed;
        }
        if let Some(io) = e
            .downcast_ref::<std::io::Error>()
            .or_else(|| http2.and_then(h2::Error::get_io))
        {
            match io.kind() {
                ErrorKind::ConnectionRefused
                | ErrorKind::ConnectionAborted
                | ErrorKind::ConnectionReset
                | ErrorKind::BrokenPipe
                | ErrorKind::NotConnected
                | ErrorKind::UnexpectedEof => return ConnectFailure::Closed,
                ErrorKind::InvalidData | ErrorKind::PermissionDenied => {
                    return ConnectFailure::Permanent
                }
                _ => {}
            }
        }
        cause = e.source();
    }
    if let Some(status) = error.downcast_ref::<tonic::Status>() {
        if status.code() == tonic::Code::Unavailable
            || (matches!(status.code(), tonic::Code::Cancelled | tonic::Code::Unknown)
                && error.source().is_some())
        {
            return ConnectFailure::Closed;
        }
    }
    ConnectFailure::Permanent
}

/// A worker of this version, and whether it has the large setting.
struct Worker {
    client: ComputeClient<Channel>,
    digest: Vec<u8>,
    large: bool,
}

impl Connection {
    async fn client(&self) -> Result<ComputeClient<Channel>, ConnectFailure> {
        #[cfg(test)]
        if let Some(channel) = &self.test_channel {
            return Ok(ComputeClient::new(channel.clone())
                .max_decoding_message_size(wire::MAX_REPLY_BYTES));
        }
        let config = self.clone();
        let endpoint = tokio::task::spawn_blocking(move || config.endpoint())
            .await
            .map_err(|_| ConnectFailure::Permanent)?
            .map_err(|_| ConnectFailure::Permanent)?;
        let ch = endpoint.connect().await.map_err(|e| classify(&e))?;
        Ok(ComputeClient::new(ch).max_decoding_message_size(wire::MAX_REPLY_BYTES))
    }

    async fn probe(&self) -> Result<(ComputeClient<Channel>, v1::DescribeReply), ConnectFailure> {
        let mut client = self.client().await?;
        let reply = client
            .describe(v1::DescribeRequest {})
            .await
            .map_err(|e| classify(&e))?
            .into_inner();
        Ok((client, reply))
    }

    // Both callers put the entire loop under one two-second timeout. The
    // request deadline can cut it shorter. Run is always outside the loop.
    async fn compatible(&self) -> Option<Worker> {
        let (client, reply) = loop {
            match self.probe().await {
                Ok(v) => break v,
                Err(ConnectFailure::Permanent) => return None,
                Err(ConnectFailure::Closed) => {
                    let jitter = u64::from(uuid::Uuid::new_v4().as_bytes()[0]) % 51;
                    tokio::time::sleep(Duration::from_millis(25 + jitter)).await;
                }
            }
        };
        // A worker with the large setting lists its limits as a second profile.
        let (profile, large) = match reply.profiles.as_slice() {
            [standard] => (standard, None),
            [standard, large] => (standard, Some(large)),
            _ => return None,
        };
        let fuel = (profile.fuel_base, profile.fuel_per_byte);
        if reply.protocol_version != wire::PROTOCOL_VERSION
            || reply.worker_sha256.len() != 32
            || reply.slots != profile.slots
            || reply.available_slots > reply.slots
            || *profile != wire::standard_limits(fuel.0, fuel.1)
            || large.is_some_and(|l| *l != wire::large_limits(fuel.0, fuel.1))
            || profile.fuel_base == 0
            || profile.fuel_per_byte == 0
        {
            return None;
        }
        Some(Worker {
            client,
            digest: reply.worker_sha256,
            large: large.is_some(),
        })
    }

    pub(crate) async fn describe(&self) -> Option<String> {
        let worker = tokio::time::timeout(Duration::from_secs(2), self.compatible())
            .await
            .ok()??;
        Some(format!("sha256:{}", hex::encode(worker.digest)))
    }
}

use super::{contract, custom_problem, problem, storage, Request};
use crate::error::CustomError;
use munarium_core::{
    evidence::EvidenceArtifact,
    sources::{
        SourceDigest, SourceHasher, SourceKey, SourceReadError, SourceReceiver, SourceStore,
    },
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::sync::mpsc;
use tokio_stream::{wrappers::ReceiverStream, Stream, StreamExt};

/// This state outlives the upload future, including its cancellation.
#[derive(Default)]
pub(super) struct Progress {
    pub executed: bool,
    pub in_flight: bool,
    pub sent: bool,
    pub worker: Option<String>,
    pub done: Option<v1::Done>,
}

fn transport(e: tonic::Status) -> Value {
    if e.code() == tonic::Code::DeadlineExceeded {
        problem::timeout()
    } else {
        problem::unavailable()
    }
}

async fn send(
    tx: &mpsc::Sender<v1::RunRequest>,
    frame: v1::run_request::Frame,
) -> Result<(), Value> {
    tx.send(v1::RunRequest { frame: Some(frame) })
        .await
        .map_err(|_| problem::unavailable())
}

/// Passes the windows of one table on to the worker, one at a time. The last
/// window stays here until the length and digest of all of them are right, so
/// a worker can never start a program on a damaged or shortened table. The
/// program goes out just before the first window.
struct Windows<'a> {
    tx: &'a mpsc::Sender<v1::RunRequest>,
    program: Option<Vec<u8>>,
    hash: SourceHasher,
    last: Vec<u8>,
    sent: &'a mut bool,
    closed: bool,
}

impl Windows<'_> {
    async fn pass(&mut self, window: Vec<u8>) {
        use v1::run_request::Frame;
        if let Some(program) = self.program.take() {
            self.closed = send(self.tx, Frame::Program(program)).await.is_err();
            *self.sent = !self.closed;
        }
        if !self.closed && !window.is_empty() {
            self.closed = send(self.tx, Frame::Table(window)).await.is_err();
        }
    }
}

#[async_trait::async_trait]
impl SourceReceiver for Windows<'_> {
    async fn receive(&mut self, _offset: u64, window: Vec<u8>) -> munarium_core::Result<()> {
        self.hash.update(&window);
        let previous = std::mem::replace(&mut self.last, window);
        if !previous.is_empty() {
            self.pass(previous).await;
        }
        if self.closed {
            return Err(munarium_core::KernelError::Storage("upload closed".into()));
        }
        Ok(())
    }
}

/// False if the worker stopped reading. It then explains why in Done.
async fn upload(
    store: &dyn SourceStore,
    key: &SourceKey,
    open: &v1::Open,
    program: &[u8],
    tx: &mpsc::Sender<v1::RunRequest>,
    sent: &mut bool,
) -> Result<bool, Value> {
    upload_from(Table::Store(store), key, open, program, tx, sent).await
}

enum Table<'a> {
    Store(&'a dyn SourceStore),
    Prepared(super::staging::Prepared),
}

async fn upload_from(
    table: Table<'_>,
    key: &SourceKey,
    open: &v1::Open,
    program: &[u8],
    tx: &mpsc::Sender<v1::RunRequest>,
    sent: &mut bool,
) -> Result<bool, Value> {
    let mut windows = Windows {
        tx,
        program: Some(program.to_vec()),
        hash: SourceHasher::default(),
        last: Vec::new(),
        sent,
        closed: false,
    };
    let read = match table {
        Table::Store(store) => store.read_to(key, open.table_bytes, &mut windows).await,
        Table::Prepared(prepared) => prepared.read_to(&mut windows).await,
    };
    if windows.closed {
        return Ok(false);
    }
    read.map_err(read_problem)?;
    match std::mem::take(&mut windows.hash).finish(open.table_bytes) {
        SourceDigest::Complete { sha256, .. } if sha256 == key.content_hash => {}
        _ => return Err(problem::mismatch(false)),
    }
    let last = std::mem::take(&mut windows.last);
    windows.pass(last).await;
    Ok(!windows.closed)
}

impl Progress {
    fn admitted(&mut self, expected: &[u8], digest: Vec<u8>) -> Result<Vec<u8>, Value> {
        if digest.len() != 32 {
            return Err(problem::unavailable());
        }
        // A proxy can pick a different compatible replica in a rolling update.
        if digest != expected {
            tracing::debug!("Worker changed between Describe and admission")
        }
        self.worker = Some(format!("sha256:{}", hex::encode(&digest)));
        Ok(digest)
    }

    async fn finish(
        &mut self,
        mut replies: impl Stream<Item = Result<v1::RunReply, tonic::Status>> + Unpin,
        digest: &[u8],
        uploaded: bool,
    ) -> Result<v1::Done, Value> {
        let Some(v1::run_reply::Frame::Done(done)) = replies
            .next()
            .await
            .transpose()
            .map_err(transport)?
            .and_then(|r| r.frame)
        else {
            return Err(problem::unavailable());
        };
        if replies
            .next()
            .await
            .transpose()
            .map_err(transport)?
            .is_some()
            || done.worker_sha256 != digest
        {
            return Err(problem::unavailable());
        }
        self.in_flight = false;
        // A worker may stop reading an upload to return a typed failure.
        // It cannot have a valid result before the last chunk.
        if !uploaded && !matches!(done.outcome, Some(v1::done::Outcome::Failure(_))) {
            return Err(problem::unavailable());
        }
        Ok(done)
    }
}

use wire::v2;
pub(super) struct Execution<'a> {
    pub request: &'a Request,
    pub artifact: &'a EvidenceArtifact,
    pub open: v1::Open,
    pub source: &'a [u8],
    pub key: SourceKey,
    pub prepared: super::staging::Prepared,
    pub progress: &'a mut Progress,
}

pub(super) struct Transfer {
    tx: mpsc::Sender<v1::RunRequest>,
    replies: tonic::Streaming<v2::TransferReply>,
    pub until: tokio::time::Instant,
}

impl Transfer {
    pub(super) async fn bind(
        channel: Channel,
        bind: &v2::Bind,
        permit: super::links::BindPermit,
    ) -> Option<Self> {
        use v2::transfer_request::Frame;
        let (tx, rx) = mpsc::channel(1);
        // No sender escapes before Ready. Sharing the v1 payload types
        // keeps the same integrity and length checks in both protocols.
        let first = v2::TransferRequest {
            frame: Some(Frame::Bind(bind.clone())),
        };
        let requests = tokio_stream::once(first)
            .take_while(move |_| permit.allows())
            .chain(
                ReceiverStream::new(rx).map(|r: v1::RunRequest| v2::TransferRequest {
                    frame: r.frame.map(|f| match f {
                        v1::run_request::Frame::Open(o) => Frame::Open(o),
                        v1::run_request::Frame::Program(bytes) => Frame::Program(bytes),
                        v1::run_request::Frame::Table(bytes) => Frame::Table(bytes),
                    }),
                }),
            );
        let sent = tokio::time::Instant::now();
        let mut replies = v2::queue_client::QueueClient::new(channel)
            .transfer(requests)
            .await
            .ok()?
            .into_inner();
        let first = replies.message().await.ok()??;
        match wire::queue::before_ready(bind, first).ok()? {
            wire::queue::Admission::Ready(ready) => Some(Self {
                tx,
                replies,
                until: sent + Duration::from_millis(ready.lifetime_ms.into()),
            }),
            wire::queue::Admission::Requeue(_) => None,
        }
    }

    pub(super) async fn execute(
        self,
        welcome: &v2::Welcome,
        execution: Execution<'_>,
    ) -> Result<Value, Value> {
        let Execution {
            request,
            artifact,
            open,
            source,
            key,
            prepared,
            progress,
        } = execution;
        let Self {
            tx, mut replies, ..
        } = self;
        send(&tx, v1::run_request::Frame::Open(open.clone())).await?;
        progress.in_flight = true;
        let admission = replies
            .message()
            .await
            .map_err(transport)?
            .ok_or_else(problem::unavailable)?;
        if let Err(f) = wire::queue::after_open(welcome, admission) {
            drop(tx);
            if replies.message().await.map_err(transport)?.is_some() {
                return Err(problem::unavailable());
            }
            return Err(problem::worker(&f, &open.profile));
        }
        let digest = progress.admitted(&welcome.worker_sha256, welcome.worker_sha256.clone())?;
        let uploaded = upload_from(
            Table::Prepared(prepared),
            &key,
            &open,
            source,
            &tx,
            &mut progress.sent,
        )
        .await?;
        drop(tx);
        let replies = replies.map(|result| {
            result.map(|r| v1::RunReply {
                frame: match r.frame {
                    Some(v2::transfer_reply::Frame::Done(d)) => Some(v1::run_reply::Frame::Done(d)),
                    _ => None,
                },
            })
        });
        let done = progress.finish(replies, &digest, uploaded).await?;
        request.result(artifact, &open, source, progress, done)
    }
}

pub(super) fn read_problem(error: SourceReadError) -> Value {
    match error {
        SourceReadError::Integrity => problem::mismatch(false),
        SourceReadError::Busy | SourceReadError::StageTimeout => {
            custom_problem(CustomError::overloaded())
        }
        SourceReadError::Store(_) => storage(),
    }
}

impl Request {
    pub(super) fn worker_open(
        &self,
        artifact: &EvidenceArtifact,
        profile: &str,
        source: &[u8],
        output_bytes: usize,
    ) -> Result<v1::Open, Value> {
        let m = &artifact.manifest;
        let hash = m
            .artifact_hash
            .strip_prefix("sha256:")
            .ok_or_else(|| problem::mismatch(false))?;
        let mut open = v1::Open {
            date_columns: Vec::new(),
            protocol_version: wire::PROTOCOL_VERSION,
            run_id: self.admission.invocation_id.clone(),
            profile: profile.into(),
            artifact_sha256: hex::decode(hash).map_err(|_| problem::mismatch(false))?,
            program_sha256: Sha256::digest(source).to_vec(),
            table_bytes: m.bytes_len as u64,
            program_bytes: source.len() as u64,
            expected_rows: m.identity.rows.map(|n| n as u64),
            columns: columns(m),
            output_bytes: output_bytes as u64,
            deadline_ms: self
                .work_deadline()
                .saturating_duration_since(tokio::time::Instant::now())
                .as_millis() as u64,
        };

        calendar::request(m, &mut open);
        Ok(open)
    }

    pub(super) async fn compute(
        &self,
        artifact: &EvidenceArtifact,
        profile: &str,
        source: &[u8],
        output_bytes: usize,
        progress: &mut Progress,
    ) -> Result<Value, Value> {
        use v1::{run_reply::Frame as Reply, run_request::Frame};
        let config = self
            .state
            .mcp
            .settings
            .compute
            .as_ref()
            .ok_or_else(problem::unavailable)?;
        let worker = tokio::time::timeout(Duration::from_secs(2), config.compatible())
            .await
            .ok()
            .flatten()
            .ok_or_else(problem::unavailable)?;
        if profile == wire::LARGE && !worker.large {
            return Err(problem::worker_without_large());
        }
        let mut client = worker.client;
        let open = self.worker_open(artifact, profile, source, output_bytes)?;
        wire::validate_open(&open).map_err(|e| problem::worker(&e, profile))?;
        let (tx, rx) = mpsc::channel(1);
        send(&tx, Frame::Open(open.clone())).await?;
        progress.in_flight = true;
        let mut replies = client
            .run(ReceiverStream::new(rx))
            .await
            .map_err(transport)?
            .into_inner();
        let digest = match replies
            .message()
            .await
            .map_err(transport)?
            .and_then(|r| r.frame)
        {
            Some(Reply::Admitted(a)) => progress.admitted(&worker.digest, a.worker_sha256)?,
            Some(Reply::Refused(r)) => {
                drop(tx);
                if replies.message().await.map_err(transport)?.is_some() {
                    return Err(problem::unavailable());
                }
                progress.in_flight = false;
                return Err(r
                    .failure
                    .as_ref()
                    .filter(|f| f.valid())
                    .map(|f| problem::worker(f, profile))
                    .unwrap_or_else(problem::unavailable));
            }
            _ => return Err(problem::unavailable()),
        };
        // Never open or fetch the object until this worker admits its lengths.
        let key = SourceKey::new(
            &self.admission.tenant_id,
            &artifact.blob_path,
            &hex::encode(&open.artifact_sha256),
        )
        .map_err(|_| storage())?;
        let store = self.state.source_store();
        let sent = upload(store.as_ref(), &key, &open, source, &tx, &mut progress.sent).await;
        drop(tx);
        let uploaded = match sent {
            Ok(uploaded) => uploaded,
            Err(problem) => {
                // The worker has less than the declared table and ends the run
                // itself. Wait for that, so that the lease can be released.
                if progress.sent {
                    let end = progress.finish(replies, &digest, false);
                    let _ = tokio::time::timeout(Duration::from_secs(2), end).await;
                }
                return Err(problem);
            }
        };
        let done = progress.finish(replies, &digest, uploaded).await?;
        self.result(artifact, &open, source, progress, done)
    }

    fn result(
        &self,
        artifact: &EvidenceArtifact,
        open: &v1::Open,
        source: &[u8],
        progress: &mut Progress,
        mut done: v1::Done,
    ) -> Result<Value, Value> {
        let m = &artifact.manifest;
        let profile = &open.profile;
        // Check the original counters before converting microseconds or
        // recording any measurements. PostgreSQL BIGINT is signed.
        if [
            done.fuel_used,
            done.peak_memory_bytes,
            done.rows_read,
            done.run_micros,
            done.total_micros,
        ]
        .into_iter()
        .any(|value| i64::try_from(value).is_err())
        {
            return Err(problem::unavailable());
        }
        let valid = wire::validate_done(open, &done);
        let dates = calendar::summary(m, open, &done);
        let outcome = done.outcome.take();
        let rows = done.rows_read;
        progress.done = Some(done);
        valid.map_err(|f| problem::worker(&f, profile))?;
        progress.executed = match &outcome {
            Some(v1::done::Outcome::CanonicalJson(_)) => true,
            Some(v1::done::Outcome::Failure(f)) => {
                f.kind() == v1::FailureKind::ProgramFailed || f.reason == "engine_fault"
            }
            None => false,
        };
        let bytes = match outcome {
            Some(v1::done::Outcome::Failure(f)) => return Err(problem::worker(&f, profile)),
            Some(v1::done::Outcome::CanonicalJson(b)) => b,
            None => return Err(problem::unavailable()),
        };
        // validate_done re-canonicalizes the wire bytes. Verify that MCP's
        // representation, including literal object keys, preserves that value.
        let result: munarium_core::json::LiteralValue =
            serde_json::from_slice(&bytes).map_err(|_| problem::unavailable())?;
        let rendered = serde_json::to_vec(&result.0).map_err(|_| problem::unavailable())?;
        if wire::canonicalize(&rendered).ok().as_ref() != Some(&bytes) {
            return Err(problem::unavailable());
        }
        let mut value = json!({"profile":contract::PROFILE,"mode":"run","derived":true,
            "evidence_id":self.id,"artifact_hash":m.artifact_hash,"rows":rows,"coverage":contract::coverage(m),
            "program_sha256":contract::sha(source),"result_sha256":contract::sha(&bytes),
            "worker":progress.worker,"invocation_id":self.admission.invocation_id});
        value["result"] = result.0;
        let spare = (open.output_bytes as usize).saturating_sub(bytes.len());
        calendar::envelope(value, dates, spare, |response| self.fits(response))
            .ok_or_else(problem::too_large)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use munarium_core::{sources::SourceReadResult, KernelError, Result as CoreResult};
    use v1::{done::Outcome, run_reply::Frame, FailureKind};

    #[test]
    fn shutdown_during_describe_is_retryable_but_protocol_errors_are_not() {
        let status =
            |reason: h2::Reason| tonic::Status::from_error(Box::new(h2::Error::from(reason)));
        assert!(classify(&status(h2::Reason::NO_ERROR)) == ConnectFailure::Closed);
        assert!(classify(&status(h2::Reason::PROTOCOL_ERROR)) == ConnectFailure::Permanent);
    }

    /// Holds one short object, or refuses every read.
    struct Stored(fn() -> Option<SourceReadError>);

    #[async_trait::async_trait]
    impl SourceStore for Stored {
        async fn read_to(
            &self,
            _: &SourceKey,
            _: u64,
            sink: &mut dyn SourceReceiver,
        ) -> SourceReadResult {
            match (self.0)() {
                Some(error) => Err(error),
                None => Ok(sink.receive(0, b"x\n1\n".to_vec()).await?),
            }
        }
        async fn put(&self, _: &SourceKey, _: &str, _: &[u8]) -> CoreResult<String> {
            unreachable!()
        }
        async fn get(&self, _: &SourceKey) -> CoreResult<Vec<u8>> {
            unreachable!()
        }
        async fn exists(&self, _: &SourceKey) -> CoreResult<bool> {
            unreachable!()
        }
        async fn delete(&self, _: &SourceKey) -> CoreResult<()> {
            unreachable!()
        }
        fn backend_id(&self) -> &'static str {
            "mem"
        }
    }

    #[tokio::test]
    async fn a_refused_read_or_a_damaged_single_window_never_leaves_server() {
        let right = hex::encode(Sha256::digest(b"x\n1\n"));
        let wrong = hex::encode(Sha256::digest(b"x\n2\n"));
        let stored: fn() -> Option<SourceReadError> = || None;
        for (read, hash, expected) in [
            (stored, &right, None),
            (stored, &wrong, Some("evidence-hash-mismatch")),
            (|| Some(SourceReadError::Busy), &right, Some("overloaded")),
            (
                || Some(SourceReadError::StageTimeout),
                &right,
                Some("overloaded"),
            ),
            (
                || Some(SourceReadError::Integrity),
                &right,
                Some("evidence-hash-mismatch"),
            ),
            (
                || Some(KernelError::Storage("offline".into()).into()),
                &right,
                Some("storage-error"),
            ),
        ] {
            let key = SourceKey::new("t", "evidence/one", hash).unwrap();
            let open = v1::Open {
                table_bytes: 4,
                ..Default::default()
            };
            let (tx, mut rx) = mpsc::channel(4);
            let mut sent = false;
            let result = upload(&Stored(read), &key, &open, b"rows => 1", &tx, &mut sent).await;
            drop(tx);
            let mut frames = 0;
            while rx.recv().await.is_some() {
                frames += 1;
            }
            match expected {
                None => assert_eq!((result.unwrap(), sent, frames), (true, true, 2)),
                Some(slug) => {
                    let problem = result.unwrap_err();
                    let kind = problem["type"].as_str().unwrap();
                    assert!(kind.ends_with(slug), "{problem}");
                    assert_eq!((sent, frames), (false, 0), "{slug}");
                }
            }
        }
    }

    #[tokio::test]
    async fn terminal_frame_is_unique_bound_to_admission_and_can_explain_a_closed_upload() {
        let mut progress = Progress::default();
        let digest = progress.admitted(&[1; 32], vec![2; 32]).unwrap();
        assert_eq!(progress.worker, Some(format!("sha256:{}", "02".repeat(32))));
        let frame = |outcome| {
            Ok(v1::RunReply {
                frame: Some(Frame::Done(v1::Done {
                    worker_sha256: digest.clone(),
                    outcome: Some(outcome),
                    rows_read: 7,
                    ..Default::default()
                })),
            })
        };
        let success = || frame(Outcome::CanonicalJson(b"null".to_vec()));
        assert!(progress
            .finish(tokio_stream::iter([success(), success()]), &digest, true)
            .await
            .is_err());
        assert!(progress
            .finish(tokio_stream::iter([success()]), &digest, false)
            .await
            .is_err());
        let failure = Outcome::Failure(v1::Failure::new(
            FailureKind::ComputeTimeout,
            "deadline",
            "",
        ));
        let done = progress
            .finish(tokio_stream::iter([frame(failure.clone())]), &digest, false)
            .await
            .unwrap();
        assert_eq!(done.rows_read, 7);
        assert_eq!(done.outcome, Some(failure));
    }
}
