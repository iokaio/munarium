// SPDX-License-Identifier: Apache-2.0
//! Statistics that an index of an older release lacks are filled by the first
//! search that needs them.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

use munarium_core::{KernelError, Result};
use munarium_store_pg::search_deadline;
use tokio::sync::watch;

type Outcome = Option<std::result::Result<(), String>>;
type Running = HashMap<String, watch::Receiver<Outcome>>;

/// The fills that run now, by pool, tenant, index version and statistic.
static RUNNING: LazyLock<Mutex<Running>> = LazyLock::new(Default::default);

fn running() -> MutexGuard<'static, Running> {
    RUNNING.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Ended(String);

impl Drop for Ended {
    fn drop(&mut self) {
        running().remove(&self.0);
    }
}

/// Without a deadline the search runs the fill itself. With one, the fill is a
/// task of its own with no limit, so that it can finish, and one for all the
/// searches that need it; each search waits for it no longer than its time.
pub(crate) async fn for_a_search(
    key: String,
    fill: impl Future<Output = Result<()>> + Send + 'static,
) -> Result<()> {
    let Some(deadline) = search_deadline::current() else {
        return fill.await;
    };
    let (mut done, sender) = {
        let mut running = running();
        match running.get(&key) {
            Some(done) => (done.clone(), None),
            None => {
                let (sender, done) = watch::channel(None);
                running.insert(key.clone(), done.clone());
                (done, Some(sender))
            }
        }
    };
    if let Some(sender) = sender {
        let ended = Ended(key);
        tokio::spawn(async move {
            let outcome = fill.await.map_err(|error| match error {
                KernelError::Storage(message) => message,
                other => other.to_string(),
            });
            drop(ended);
            // No search may be left that waits for it.
            let _ = sender.send(Some(outcome));
        });
    }
    let waited = tokio::time::timeout_at(deadline.into(), done.wait_for(Option::is_some)).await;
    match waited {
        Err(_) => Err(search_deadline::refused()),
        Ok(Ok(outcome)) => match outcome.as_ref() {
            Some(Err(message)) => Err(KernelError::Storage(message.clone())),
            _ => Ok(()),
        },
        Ok(Err(_)) => Err(KernelError::Storage(
            "the fill of index statistics ended early".into(),
        )),
    }
}
