// SPDX-License-Identifier: Apache-2.0
//! Staged close for the REST transport (RFC 9112 section 9.6).
//!
//! On an early refusal Hyper can finish writing while the client is still
//! uploading. Dropping a socket with unread input can reset it and erase
//! the response on the client. Half-close first, then briefly discard raw
//! bytes below HTTP and TLS. No rejected body reaches a handler or decoder.

use axum::body::Body;
use axum::extract::Request;
use axum::http::{header::CONNECTION, HeaderValue, Version};
use axum::middleware::Next;
use axum::response::Response;
use axum::Router;
use std::future::Future;
use std::io::{self, IoSlice};
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::task::{ready, Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Semaphore, SemaphorePermit};
use tokio::time::{sleep, Sleep};

// Best effort only. A peer that keeps sending must not hold up shutdown,
// grow a request buffer, or start an unbounded number of drain tasks.
// DISCARD_LIMIT bounds only bytes discarded after the write half closes.
// It has no effect on request sizes, so it is outside the published limits.
const DISCARD_LIMIT: usize = 8 * 1024 * 1024;
const CLOSE_TIMEOUT: Duration = Duration::from_millis(250);
static CLOSING: Semaphore = Semaphore::const_new(64);

pub struct RestListener(pub TcpListener);

/// The REST router as a socket serves it.
pub fn served(router: Router) -> Router {
    router.layer(axum::middleware::from_fn(close_after_unread_body))
}

/// After a reply given while the request body is not read to its end, hyper
/// closes an HTTP/1 connection unless the rest has already arrived, and does
/// not say so in the reply. A client that keeps the connection would then lose
/// its next request, so the reply names the close. The rest of the body is not
/// read to save the connection.
async fn close_after_unread_body(request: Request, next: Next) -> Response {
    if request.version() >= Version::HTTP_2 || http_body::Body::is_end_stream(request.body()) {
        return next.run(request).await;
    }
    let read = Arc::new(AtomicBool::new(false));
    let request = request.map(|inner| {
        Body::new(Watched {
            inner,
            read: read.clone(),
        })
    });
    let mut response = next.run(request).await;
    if !read.load(Ordering::Relaxed) {
        response
            .headers_mut()
            .insert(CONNECTION, HeaderValue::from_static("close"));
    }
    response
}

/// A request body that records whether its end was reached.
struct Watched {
    inner: Body,
    read: Arc<AtomicBool>,
}

impl http_body::Body for Watched {
    type Data = <Body as http_body::Body>::Data;
    type Error = <Body as http_body::Body>::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<http_body::Frame<Self::Data>, Self::Error>>> {
        let frame = ready!(Pin::new(&mut self.inner).poll_frame(cx));
        if frame.is_none() || http_body::Body::is_end_stream(&self.inner) {
            self.read.store(true, Ordering::Relaxed);
        }
        Poll::Ready(frame)
    }

    fn is_end_stream(&self) -> bool {
        http_body::Body::is_end_stream(&self.inner)
    }

    fn size_hint(&self) -> http_body::SizeHint {
        http_body::Body::size_hint(&self.inner)
    }
}

impl axum::serve::Listener for RestListener {
    type Io = RestSocket;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        let (stream, addr) = axum::serve::Listener::accept(&mut self.0).await;
        (RestSocket::new(stream), addr)
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.0.local_addr()
    }
}

pub struct RestSocket {
    stream: TcpStream,
    closing: Option<Closing>,
}

struct Closing {
    _permit: SemaphorePermit<'static>,
    deadline: Pin<Box<Sleep>>,
    remaining: usize,
}

impl RestSocket {
    pub fn new(stream: TcpStream) -> Self {
        Self {
            stream,
            closing: None,
        }
    }
}

impl AsyncRead for RestSocket {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_read(cx, buf)
    }
}

impl AsyncWrite for RestSocket {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write(cx, buf)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.stream.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let Self { stream, closing } = self.get_mut();
        let state = match closing {
            Some(state) => state,
            None => {
                ready!(Pin::new(&mut *stream).poll_shutdown(cx))?;
                let Ok(permit) = CLOSING.try_acquire() else {
                    return Poll::Ready(Ok(()));
                };
                closing.insert(Closing {
                    _permit: permit,
                    deadline: Box::pin(sleep(CLOSE_TIMEOUT)),
                    remaining: DISCARD_LIMIT,
                })
            }
        };
        let mut scratch = [0; 8192];
        while state.remaining != 0 && state.deadline.as_mut().poll(cx).is_pending() {
            let n = state.remaining.min(scratch.len());
            let mut buf = ReadBuf::new(&mut scratch[..n]);
            if ready!(Pin::new(&mut *stream).poll_read(cx, &mut buf)).is_err()
                || buf.filled().is_empty()
            {
                break;
            }
            state.remaining -= buf.filled().len();
        }
        Poll::Ready(Ok(()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::time::timeout;

    #[tokio::test]
    async fn idle_peer_sees_eof_and_cannot_hold_the_closing_socket() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut peer = TcpStream::connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        let mut socket = RestSocket::new(listener.accept().await.unwrap().0);
        let mut eof = [0; 1];
        timeout(Duration::from_secs(2), async {
            let (sent, received) = tokio::join!(socket.shutdown(), peer.read(&mut eof));
            sent.unwrap();
            assert_eq!(received.unwrap(), 0);
        })
        .await
        .expect("shutdown must finish even though the peer kept its write half open");
    }
}
