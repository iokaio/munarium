// SPDX-License-Identifier: Apache-2.0
//! The side that asks. Each search Server is tried once, the free one first.
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use munarium_retrieval::executor::ArtifactExecution;
use munarium_retrieval::holders::{IndexHolders, IndexQuery, Unanswered};
use munarium_search_wire::v1::{search_client::SearchClient, QueryReply, QueryRequest};
use prost::Message;
use tonic::transport::{Certificate, Channel, ClientTlsConfig, Endpoint, Identity};
use tonic::{Code, Status};

use super::{Calls, Files, FILES, REPLY_BYTES, REQUEST_BYTES, SERVERS};

/// A connection is replaced after this time, and the certificates are read
/// again for the new one.
const RENEW: Duration = Duration::from_secs(5 * 60);
/// A search Server that did not respond is asked last for this time. Then one
/// question finds out whether it is back.
const REST: Duration = Duration::from_secs(5);

pub(crate) struct SearchServers {
    pub(super) servers: Vec<SearchServer>,
    files: Files,
}

pub(super) struct SearchServer {
    origin: String,
    pub(super) open: AtomicUsize,
    link: Mutex<Link>,
}

#[derive(Default)]
struct Link {
    channel: Option<(Instant, Channel)>,
    failed: Option<Instant>,
}

/// Every origin and the files can be used now.
pub(super) fn check(calls: &Calls) -> Result<(), String> {
    for origin in &calls.servers {
        endpoint(origin, &calls.files)?;
    }
    Ok(())
}

fn endpoint(origin: &str, files: &Files) -> Result<Endpoint, String> {
    let wrong = || format!("{SERVERS}: '{origin}' must be an HTTPS origin without credentials");
    let endpoint = Endpoint::from_shared(origin.to_owned()).map_err(|_| wrong())?;
    let uri = endpoint.uri();
    if uri.scheme_str() != Some("https")
        || uri.host().is_none()
        || uri.path() != "/"
        || uri.query().is_some()
        || uri.authority().is_some_and(|a| a.as_str().contains('@'))
    {
        return Err(wrong());
    }
    let read = |path: &str, key: &str| std::fs::read(path).map_err(|e| format!("{key}: {e}"));
    let [ca, cert, key] = FILES;
    let tls = ClientTlsConfig::new()
        .ca_certificate(Certificate::from_pem(read(&files.ca, ca)?))
        .identity(Identity::from_pem(
            read(&files.cert, cert)?,
            read(&files.key, key)?,
        ));
    endpoint
        .connect_timeout(Duration::from_secs(2))
        .tcp_nodelay(true)
        // A machine that is lost closes no connection.
        .http2_keep_alive_interval(Duration::from_secs(5))
        .keep_alive_timeout(Duration::from_secs(3))
        .tls_config(tls)
        .map_err(|_| format!("{ca}, {cert} or {key} holds no usable certificate or key"))
}

impl SearchServers {
    pub(crate) fn new(calls: Calls) -> Self {
        Self {
            servers: calls
                .servers
                .into_iter()
                .map(|origin| SearchServer {
                    origin,
                    open: AtomicUsize::new(0),
                    link: Mutex::default(),
                })
                .collect(),
            files: calls.files,
        }
    }

    /// Working ones first, then the one with the fewest open questions of this
    /// process. Equals keep to one order for each index, so that not all of
    /// them have to hold every index open.
    fn order(&self, index_version_id: &str) -> Vec<&SearchServer> {
        let mut order: Vec<_> = self
            .servers
            .iter()
            .map(|server| {
                let mut hash = DefaultHasher::new();
                (index_version_id, &server.origin).hash(&mut hash);
                let open = server.open.load(Relaxed);
                ((server.rests(), open, hash.finish()), server)
            })
            .collect();
        order.sort_by_key(|(rank, _)| *rank);
        order.into_iter().map(|(_, server)| server).collect()
    }
}

#[async_trait::async_trait]
impl IndexHolders for SearchServers {
    async fn search(&self, query: IndexQuery) -> Result<ArtifactExecution, Unanswered> {
        let question = super::wire::question(&query);
        let bytes = question.encoded_len();
        if bytes > REQUEST_BYTES {
            return Err(Unanswered::Refused(format!(
                "the search has {bytes} bytes, and {REQUEST_BYTES} is the most that a search \
                 Server accepts"
            )));
        }
        let mut busy = false;
        for server in self.order(query.index_version_id()) {
            let status = match server.ask(&self.files, question.clone()).await {
                Ok(reply) => match super::wire::execution(&query.artifacts, reply) {
                    Some(found) => return Ok(found),
                    None => Status::data_loss("the answer is not for this question"),
                },
                Err(status) => status,
            };
            match status.code() {
                // The second Server could only say the same.
                Code::InvalidArgument | Code::OutOfRange => {
                    return Err(Unanswered::Refused(status.message().to_owned()));
                }
                Code::ResourceExhausted => busy = true,
                code => tracing::warn!(
                    server = %server.origin, %code, error = status.message(),
                    index_version_id = %query.index_version_id(),
                    "a search Server gave no answer"
                ),
            }
        }
        if busy {
            return Err(Unanswered::Busy);
        }
        Err(Unanswered::NotHeld(format!(
            "none of the {} search Servers holds the index and can be reached",
            self.servers.len()
        )))
    }
}

/// One open question. It also ends when its caller goes away.
struct Open<'a>(&'a AtomicUsize);

impl Drop for Open<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Relaxed);
    }
}

impl SearchServer {
    fn link(&self) -> std::sync::MutexGuard<'_, Link> {
        self.link
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn rests(&self) -> bool {
        let mut link = self.link();
        match link.failed {
            None => false,
            Some(at) if at.elapsed() < REST => true,
            // This question finds out. The next ones still go elsewhere.
            Some(_) => {
                link.failed = Some(Instant::now());
                false
            }
        }
    }

    fn channel(&self, files: &Files) -> Result<Channel, String> {
        let mut link = self.link();
        if let Some((since, channel)) = &link.channel {
            if since.elapsed() < RENEW {
                return Ok(channel.clone());
            }
        }
        let channel = endpoint(&self.origin, files)?.connect_lazy();
        link.channel = Some((Instant::now(), channel.clone()));
        Ok(channel)
    }

    async fn ask(&self, files: &Files, question: QueryRequest) -> Result<QueryReply, Status> {
        self.open.fetch_add(1, Relaxed);
        let _open = Open(&self.open);
        let asked = async {
            let channel = self.channel(files).map_err(Status::unavailable)?;
            let mut request = tonic::Request::new(question);
            if let Some(context) = munarium_providers::request_context::current() {
                let mut headers = axum::http::HeaderMap::new();
                context.write(&mut headers);
                *request.metadata_mut() = tonic::metadata::MetadataMap::from_headers(headers);
            }
            SearchClient::new(channel)
                .max_encoding_message_size(REQUEST_BYTES)
                .max_decoding_message_size(REPLY_BYTES)
                .query(request)
                .await
        };
        let answer = asked.await.map(tonic::Response::into_inner);
        let responded = !answer.as_ref().is_err_and(|status| {
            !matches!(
                status.code(),
                Code::InvalidArgument
                    | Code::OutOfRange
                    | Code::ResourceExhausted
                    | Code::FailedPrecondition
            )
        });
        let mut link = self.link();
        if responded {
            link.failed = None;
        } else {
            link.failed = Some(Instant::now());
            link.channel = None;
        }
        answer
    }
}
