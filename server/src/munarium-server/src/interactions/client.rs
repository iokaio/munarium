// SPDX-License-Identifier: Apache-2.0
//! The transport owns the sender. Only reads and the Matrix wait race it.
//! An operation with an effect keeps its task and the audit reservation.
use super::Owner;
use munarium_store_pg::audit_split::receipts::{self, Effect};
use std::future::Future;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, OnceLock,
};
use tokio::sync::watch;

#[derive(Clone)]
pub(crate) struct Client {
    closed: watch::Receiver<()>,
    cancelled: Arc<AtomicBool>,
    checked: Arc<OnceLock<Checked>>,
    effect: Arc<OnceLock<Effect>>,
}

struct Checked {
    jti: String,
    uid: String,
    owner: Owner,
}

tokio::task_local! { static CLIENT: Client; }

pub(crate) fn channel() -> (watch::Sender<()>, Client) {
    let (sender, closed) = watch::channel(());
    (
        sender,
        Client {
            closed,
            cancelled: Arc::default(),
            checked: Arc::default(),
            effect: Arc::default(),
        },
    )
}

/// The HTTP transport may already own the sender. A second channel here
/// would keep a tool running after its original caller disconnected.
/// Calls outside middleware own a sender for their own request lifetime.
pub(crate) fn for_tool() -> (Option<watch::Sender<()>>, Client) {
    if let Ok(client) = CLIENT.try_with(Clone::clone) {
        return (
            None,
            Client {
                effect: Arc::default(),
                ..client
            },
        );
    }
    let (sender, client) = channel();
    (Some(sender), client)
}

pub(crate) fn set_effect(effect: Effect) -> bool {
    CLIENT
        .try_with(|c| c.effect.set(effect).is_ok())
        .unwrap_or(false)
}

impl Client {
    pub(crate) fn with_effect(self, effect: Option<Effect>) -> Self {
        if let Some(key) = effect {
            let _ = self.effect.set(key);
        }
        self
    }
    pub(crate) fn scope<F: Future>(self, f: F) -> impl Future<Output = F::Output> {
        receipts::scope(self.effect.clone(), CLIENT.scope(self, f))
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

/// Keep what the check of the application token has read for the audit record
/// of the same request. An issuance never changes its owner.
pub(crate) fn checked(access: &munarium_access::AccessCtx, owner: Owner) {
    let _ = CLIENT.try_with(|client| {
        client.checked.get_or_init(|| Checked {
            jti: access.jti.clone(),
            uid: access.uid.clone(),
            owner,
        });
    });
}

/// The owner of this token, if this request has checked it for this user.
pub(crate) fn owner(jti: Option<&str>, uid: &str) -> Option<Owner> {
    let jti = jti?;
    CLIENT
        .try_with(|client| {
            let checked = client.checked.get()?;
            (checked.jti == jti && checked.uid == uid).then(|| checked.owner.clone())
        })
        .ok()
        .flatten()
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
