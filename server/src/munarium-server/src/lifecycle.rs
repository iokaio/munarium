// SPDX-License-Identifier: Apache-2.0
//! Ownership of background work for one server instance.
//!
//! A subsystem initializes a typed handle from its inputs and starts its
//! loops here, at the point where those inputs become available. Keep the
//! owner local until construction succeeds. Dropping it on any error cancels
//! everything registered so far, even if a sender or pool survives.
//!
//! Serving planes and the job builder share a grace period. The PostgreSQL
//! interaction writer gets a short final flush once serving has stopped.
//! Other loops stay live through drain and stop together at its end. Only
//! then does the Server remove its heartbeat.

use std::future::Future;
use std::sync::Mutex;
use tokio::task::JoinSet;

/// Interrupt work immediately but let the task retire any pre-claim
/// progress it published. Each replica has its own stop channel.
pub(crate) struct Builder {
    pub(crate) task: tokio::task::JoinHandle<()>,
    stop: tokio::sync::oneshot::Sender<()>,
}

impl Builder {
    pub(crate) fn spawn<F>(run: impl FnOnce(tokio::sync::oneshot::Receiver<()>) -> F) -> Self
    where
        F: Future<Output = ()> + Send + 'static,
    {
        let (stop, stopped) = tokio::sync::oneshot::channel();
        Self {
            task: tokio::spawn(run(stopped)),
            stop,
        }
    }

    pub(crate) fn interrupt(self) {
        let _ = self.stop.send(());
    }
}

#[derive(Default)]
pub(crate) struct Workers {
    tasks: Mutex<JoinSet<()>>,
    // Taken for a graceful stop. On failed startup this is still ours.
    builder: Mutex<Option<Builder>>,
}

impl Workers {
    pub(crate) fn start(
        &self,
        worker: impl Future<Output = ()> + Send + 'static,
    ) -> tokio::task::AbortHandle {
        self.tasks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .spawn(worker)
    }

    pub(crate) fn register_builder(&self, handle: Builder) {
        *self.builder.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle);
    }

    pub(crate) fn has_builder(&self) -> bool {
        self.builder
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
    }

    pub(crate) fn take_builder(&self) -> Option<Builder> {
        self.builder
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
    }

    pub(crate) fn shutdown(&self) {
        if let Some(handle) = self.take_builder() {
            handle.interrupt();
        }
        self.tasks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .abort_all();
    }

    /// Stops every loop and waits until none of them can act any more.
    pub(crate) async fn stopped(&self) {
        self.shutdown();
        let mut tasks = std::mem::take(&mut *self.tasks.lock().unwrap_or_else(|e| e.into_inner()));
        while tasks.join_next().await.is_some() {}
    }
}

impl Drop for Workers {
    fn drop(&mut self) {
        self.shutdown();
    }
}

// Use real listeners and a synthetic stop request. No process-wide signal
// is sent to other tests running in this binary.
#[cfg(test)]
pub(crate) mod tests {
    use crate::{config::AuthMode, AppState, Listeners, Planes};
    use std::time::Duration;

    pub(crate) fn listeners() -> Listeners {
        Listeners {
            transport: None,
            bootstrap: false,
            listener_tls: None,
            serves_tls: false,
            shutdown_delay: Duration::ZERO,
        }
    }

    #[tokio::test]
    async fn lifecycle_failed_grpc_start_closes_rest_and_background_work() {
        let occupied = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let grpc = occupied.local_addr().unwrap();
        let mut config =
            crate::providers_api::usage_tests::test_config(None, AuthMode::Disabled, false);
        let reservation = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let rest = reservation.local_addr().unwrap();
        config.http_addr = rest.to_string();
        let state = AppState::new(config).await.unwrap();
        drop(reservation);
        let error = listeners().run(&state, Some(grpc), None).await.unwrap_err();
        assert!(error.starts_with(&format!("bind gRPC {grpc}:")), "{error}");
        let _rebound = tokio::net::TcpListener::bind(rest).await.unwrap();
        tokio::time::timeout(Duration::from_secs(2), state.interactions_tx.closed())
            .await
            .expect("startup returned with its interaction writer still running");
    }

    #[tokio::test]
    async fn lifecycle_ops_is_optional_and_two_starts_drain_independently() {
        let occupied = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        for grpc in [None, Some("127.0.0.1:0".parse().unwrap())] {
            let mut config =
                crate::providers_api::usage_tests::test_config(None, AuthMode::Disabled, false);
            config.ops_addr = occupied.local_addr().unwrap().to_string();
            let state = AppState::new(config).await.unwrap();
            let mut tasks = Planes::new();
            let shutdown = listeners()
                .start(&state, &mut tasks, grpc, None)
                .await
                .unwrap();
            assert_eq!(tasks.len(), 1 + usize::from(grpc.is_some()));
            assert!(!state.draining.load(std::sync::atomic::Ordering::Acquire));
            shutdown.request();
            assert!(!crate::drain(&state, tasks, shutdown).await);
            assert!(state.draining.load(std::sync::atomic::Ordering::Acquire));
            tokio::time::timeout(Duration::from_secs(2), state.interactions_tx.closed())
                .await
                .unwrap();
        }
    }
}
