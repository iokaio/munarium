// SPDX-License-Identifier: Apache-2.0
//! The side that holds the indexes: its own listener with one service.
use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::http::{Request, Response as HttpResponse};
use munarium_limits::Limit;
use munarium_retrieval::holders::{HeldIndexes, Unanswered};
use munarium_search_wire::v1::search_server::{Search, SearchServer};
use munarium_search_wire::v1::{
    PartReply, PartRequest, QueryReply, QueryRequest, ReadyReply, ReadyRequest,
};
use munarium_search_wire::PROTOCOL;
use prost::Message;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_rustls::rustls::pki_types::ServerName;
use tokio_rustls::{rustls, server::TlsStream, TlsAcceptor};
use tonic::body::BoxBody;
use tonic::{Response, Status};

use super::{Files, Listener, FILES, REPLY_BYTES, REQUEST_BYTES};
use crate::error::CustomError;
use crate::state::AppState;

/// The files can be used now.
pub(super) fn check(listener: &Listener) -> Result<(), String> {
    tls(&listener.files).map(drop).map_err(|e| {
        let [ca, cert, key] = FILES;
        format!("{ca}, {cert} or {key}: {e}")
    })
}

fn tls(files: &Files) -> io::Result<TlsAcceptor> {
    let config = crate::platform_tls::mutual_tls(&files.ca, &files.cert, &files.key, &["h2"])?;
    Ok(TlsAcceptor::from(Arc::new(config)))
}

/// Bind, then serve until the shutdown, at most `places` searches at a time.
pub(crate) async fn listen<F>(
    state: &Arc<AppState>,
    listener: &Listener,
    held: Arc<HeldIndexes>,
    places: usize,
    shutdown: impl Fn() -> F,
) -> Result<
    (
        SocketAddr,
        impl Future<Output = Result<(), tonic::transport::Error>>,
    ),
    String,
>
where
    F: Future<Output = ()> + Send + 'static,
{
    let addr = listener.addr;
    let socket = TcpListener::bind(addr)
        .await
        .map_err(|e| format!("bind search {addr}: {e}"))?;
    let addr = socket.local_addr().map_err(|e| e.to_string())?;
    let (connections, incoming) = tokio::sync::mpsc::channel(1);
    state.workers.start(accept(
        socket,
        listener.files.clone(),
        listener.client.clone(),
        connections,
        shutdown(),
    ));
    let service = SearchServer::new(Holder {
        state: Arc::clone(state),
        held,
        places: Arc::new(Semaphore::new(places.min(Semaphore::MAX_PERMITS))),
        most: places,
    })
    .max_decoding_message_size(REQUEST_BYTES)
    .max_encoding_message_size(REPLY_BYTES);
    let state = Arc::clone(state);
    let layer = tower::layer::layer_fn(move |inner| {
        crate::correlation::Grpc(Counted {
            inner,
            state: Arc::clone(&state),
        })
    });
    let server = tonic::transport::Server::builder()
        // One connection can use every place and still hear that none is free.
        .max_concurrent_streams(u32::try_from(places).unwrap_or(u32::MAX).saturating_add(64))
        .layer(layer)
        .add_service(service)
        .serve_with_incoming_shutdown(
            tokio_stream::wrappers::ReceiverStream::new(incoming),
            shutdown(),
        );
    Ok((addr, server))
}

/// A connection counts only once its certificate names a Server that may ask.
async fn accept(
    socket: TcpListener,
    files: Files,
    client: ServerName<'static>,
    connections: tokio::sync::mpsc::Sender<io::Result<TlsStream<TcpStream>>>,
    shutdown: impl Future<Output = ()>,
) {
    let mut pending = tokio::task::JoinSet::new();
    tokio::pin!(shutdown);
    loop {
        tokio::select! {
            () = &mut shutdown => return,
            connection = socket.accept(), if pending.len() < 64 => {
                let Ok((stream, _)) = connection else {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                };
                let (files, client) = (files.clone(), client.clone());
                pending.spawn(async move {
                    let enter = enter(stream, &files, &client);
                    tokio::time::timeout(Duration::from_secs(5), enter).await
                });
            }
            Some(done) = pending.join_next() => match done {
                Ok(Ok(Ok(stream))) => {
                    if connections.send(Ok(stream)).await.is_err() {
                        return;
                    }
                }
                Ok(Ok(Err(error))) => {
                    tracing::warn!(%error, "a connection for searches was refused");
                }
                _ => {}
            }
        }
    }
}

async fn enter(
    stream: TcpStream,
    files: &Files,
    client: &ServerName<'static>,
) -> io::Result<TlsStream<TcpStream>> {
    stream.set_nodelay(true)?;
    let stream = tls(files)?.accept(stream).await?;
    let certificate = stream
        .get_ref()
        .1
        .peer_certificates()
        .and_then(|chain| chain.first())
        .ok_or_else(|| io::Error::other("the client has no certificate"))?;
    rustls::server::ParsedCertificate::try_from(certificate)
        .and_then(|certificate| rustls::client::verify_server_name(&certificate, client))
        .map_err(|_| io::Error::other("the certificate of the client has another name"))?;
    Ok(stream)
}

struct Holder {
    state: Arc<AppState>,
    held: Arc<HeldIndexes>,
    places: Arc<Semaphore>,
    most: usize,
}

impl Holder {
    /// A free place, for a question that this release can read.
    fn place(&self, protocol: u32) -> Result<OwnedSemaphorePermit, Status> {
        if protocol != PROTOCOL {
            return Err(Status::failed_precondition(format!(
                "the question has protocol {protocol}, and this search Server knows {PROTOCOL}"
            )));
        }
        Arc::clone(&self.places)
            .try_acquire_owned()
            .map_err(|_| CustomError::at_capacity(Limit::PlaneRequests, self.most).to_status())
    }
}

fn status(why: Unanswered) -> Status {
    match why {
        Unanswered::Busy => Status::resource_exhausted("no place is free"),
        Unanswered::NotHeld(why) => Status::failed_precondition(why),
        Unanswered::Refused(why) => Status::invalid_argument(why),
    }
}

fn sized<M: Message>(reply: M) -> Result<Response<M>, Status> {
    let bytes = reply.encoded_len();
    if bytes > REPLY_BYTES {
        return Err(Status::out_of_range(format!(
            "the hits have {bytes} bytes, and {REPLY_BYTES} is the most in one answer; ask for \
             fewer hits"
        )));
    }
    Ok(Response::new(reply))
}

#[tonic::async_trait]
impl Search for Holder {
    async fn query(
        &self,
        request: tonic::Request<QueryRequest>,
    ) -> Result<Response<QueryReply>, Status> {
        let asked = request.into_inner();
        let place = self.place(asked.protocol)?;
        let query = super::wire::query(asked);
        let artifacts = query.artifacts.clone();
        let found = self.held.search(query, place).await.map_err(status)?;
        sized(super::wire::answer(&artifacts, found))
    }

    async fn part(
        &self,
        request: tonic::Request<PartRequest>,
    ) -> Result<Response<PartReply>, Status> {
        let PartRequest { question, step } = request.into_inner();
        let (Some(question), Some(step)) = (question, step) else {
            return Err(Status::failed_precondition(
                "this search Server does not know the question",
            ));
        };
        let place = self.place(question.protocol)?;
        let (query, step) = (super::wire::query(question), super::wire::step(step));
        let found = self.held.part(query, step, place).await.map_err(status)?;
        sized(super::wire::part_answer(found))
    }

    async fn ready(
        &self,
        request: tonic::Request<ReadyRequest>,
    ) -> Result<Response<ReadyReply>, Status> {
        let asked = request.into_inner().division;
        let share = self.held.share.as_ref();
        let share = share.filter(|s| s.divisions.iter().any(|d| d.digest() == asked));
        let Some(share) = share else {
            return Err(Status::failed_precondition(
                "this search Server does not know the list of groups",
            ));
        };
        Ok(Response::new(ReadyReply {
            ready: self.state.datastore_readiness().admits(),
            group: share.group.clone(),
        }))
    }
}

/// Counts the bytes of question and answer in the memory of this process.
#[derive(Clone)]
struct Counted<S> {
    inner: S,
    state: Arc<AppState>,
}

impl<S> tower::Service<Request<BoxBody>> for Counted<S>
where
    S: tower::Service<Request<BoxBody>, Response = HttpResponse<BoxBody>> + Clone + Send + 'static,
    S::Future: Send + 'static,
{
    type Response = S::Response;
    type Error = S::Error;
    type Future =
        std::pin::Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn poll_ready(
        &mut self,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, request: Request<BoxBody>) -> Self::Future {
        let next = self.inner.clone();
        let inner = std::mem::replace(&mut self.inner, next);
        Box::pin(crate::grpc_body::counted(
            Arc::clone(&self.state),
            request,
            inner,
        ))
    }
}
