// SPDX-License-Identifier: Apache-2.0
//! Keep admission on the authenticated socket that received the ticket.
use super::*;
use std::{
    io,
    pin::Pin,
    task::{Context, Poll},
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::TcpStream,
    sync::OwnedSemaphorePermit,
};
use tokio_rustls::server::TlsStream;
use tonic::{
    codegen::{http, Service},
    server::NamedService,
    transport::server::Connected,
};
use wire::queue_server::QueueServer;

pub(super) struct Socket {
    io: TlsStream<TcpStream>,
    deadline: Option<Pin<Box<dyn std::future::Future<Output = ()> + Send + Sync>>>,
    pub connection: Connection,
    pub _permit: OwnedSemaphorePermit,
}
impl Socket {
    pub(super) fn new(
        io: TlsStream<TcpStream>,
        connection: Connection,
        permit: OwnedSemaphorePermit,
    ) -> Self {
        let mut rotation = connection.rotation.clone();
        let end = connection.start + QUEUE_AGE;
        // A control stream can outlive graceful HTTP/2 shutdown. Wake even an
        // idle socket and abort transport at the earlier absolute deadline.
        let deadline = Box::pin(async move {
            let cutoff = tokio::select! {
                _ = sleep_until(end) => return,
                _ = rotation.changed() => *rotation.borrow(),
            };
            sleep_until(cutoff.unwrap_or(end).min(end)).await;
        });
        Self {
            io,
            connection,
            deadline: Some(deadline),
            _permit: permit,
        }
    }

    fn check(&mut self, cx: &mut Context<'_>) -> io::Result<()> {
        if let Some(timer) = &mut self.deadline {
            if timer.as_mut().poll(cx).is_pending() {
                return Ok(());
            }
            self.deadline = None;
        }
        Err(io::ErrorKind::ConnectionAborted.into())
    }
}
impl Connected for Socket {
    type ConnectInfo = Connection;
    fn connect_info(&self) -> Connection {
        self.connection.clone()
    }
}
impl AsyncRead for Socket {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        self.check(cx)?;
        Pin::new(&mut self.io).poll_read(cx, buf)
    }
}
impl AsyncWrite for Socket {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.check(cx)?;
        Pin::new(&mut self.io).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.check(cx)?;
        Pin::new(&mut self.io).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.check(cx)?;
        Pin::new(&mut self.io).poll_shutdown(cx)
    }
}

// Pick limits before tonic buffers a message. Checking encoded_len after
// decoding alone would ignore unknown fields and duplicate oneof values.
#[derive(Clone)]
pub(super) struct Routes(pub QueueServer<QueueService>, pub usize);
impl NamedService for Routes {
    const NAME: &'static str = QueueServer::<QueueService>::NAME;
}
impl<B> Service<http::Request<B>> for Routes
where
    QueueServer<QueueService>: Service<http::Request<B>>,
{
    type Response = <QueueServer<QueueService> as Service<http::Request<B>>>::Response;
    type Error = <QueueServer<QueueService> as Service<http::Request<B>>>::Error;
    type Future = <QueueServer<QueueService> as Service<http::Request<B>>>::Future;
    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        <QueueServer<QueueService> as Service<http::Request<B>>>::poll_ready(&mut self.0, cx)
    }
    fn call(&mut self, req: http::Request<B>) -> Self::Future {
        let (input, output) = if req.uri().path() == "/munarium.compute.v2.Queue/Transfer" {
            (MAX_REQUEST_BYTES, MAX_REPLY_BYTES)
        } else {
            (CONTROL_BYTES, self.1)
        };
        self.0
            .clone()
            .max_decoding_message_size(input)
            .max_encoding_message_size(output)
            .call(req)
    }
}
