// SPDX-License-Identifier: Apache-2.0
//! The transport owns the sender. Only reads and the Matrix wait race it.
//! An operation with an effect keeps its task and the audit reservation.
use std::future::Future;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use tokio::sync::watch;

#[derive(Clone)]
pub(crate) struct Client {
    closed: watch::Receiver<()>,
    cancelled: Arc<AtomicBool>,
}

tokio::task_local! { static CLIENT: Client; }

pub(crate) fn channel() -> (watch::Sender<()>, Client) {
    let (sender, closed) = watch::channel(());
    (
        sender,
        Client {
            closed,
            cancelled: Arc::default(),
        },
    )
}

/// The HTTP transport may already own the sender. A second channel here
/// would keep a tool running after its original caller disconnected.
/// Calls outside middleware own a sender for their own request lifetime.
pub(crate) fn for_tool() -> (Option<watch::Sender<()>>, Client) {
    if let Ok(client) = CLIENT.try_with(Clone::clone) {
        return (None, client);
    }
    let (sender, client) = channel();
    (Some(sender), client)
}

impl Client {
    pub(crate) fn scope<F: Future>(self, f: F) -> impl Future<Output = F::Output> {
        CLIENT.scope(self, f)
    }
}

pub(crate) fn inherit<F: Future>(f: F) -> impl Future<Output = F::Output> {
    let client = CLIENT.try_with(Clone::clone).ok();
    async move {
        match client {
            Some(client) => client.scope(f).await,
            None => f.await,
        }
    }
}

pub(crate) async fn read<F: Future>(f: F) -> Option<F::Output> {
    let Ok(mut client) = CLIENT.try_with(Clone::clone) else {
        return Some(f.await);
    };
    tokio::select! {
        biased;
        _ = client.closed.changed()=>{
            client.cancelled.store(true, Ordering::Release);
            None
        }
        output=f=>Some(output),
    }
}

pub(crate) fn cancelled() -> bool {
    CLIENT
        .try_with(|c| c.cancelled.load(Ordering::Acquire))
        .unwrap_or(false)
}

#[cfg(test)]
#[tokio::test]
async fn nested_tool_stops_when_transport_drops() {
    let (sender, client) = channel();
    client
        .scope(async {
            let (_guard, watcher) = for_tool();
            drop(sender);
            assert_eq!(watcher.scope(read(std::future::ready(1))).await, None);
            assert!(cancelled());
        })
        .await;
}
