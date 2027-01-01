// SPDX-License-Identifier: Apache-2.0
//! One queue per process. Only the writer thread touches request diagnostics on standard error.
use std::{
    collections::VecDeque,
    io::{self, Write},
    sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock},
    time::Duration,
};

const QUEUE_BYTES: usize = 1024 * 1024;
const EXIT_WAIT: Duration = Duration::from_millis(250);
static OUTPUT: OnceLock<Arc<Queue>> = OnceLock::new();

#[derive(Default)]
struct Pending {
    lines: VecDeque<Box<[u8]>>,
    bytes: usize,
    dropped: u64,
    writing: bool,
    unavailable: bool,
}
#[derive(Default)]
struct Queue {
    state: Mutex<Pending>,
    ready: Condvar,
    drained: Condvar,
}

impl Queue {
    fn lock(&self) -> MutexGuard<'_, Pending> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn push(&self, line: &[u8]) {
        let mut state = self.lock();
        if state.unavailable || line.len() > QUEUE_BYTES {
            state.dropped = state.dropped.saturating_add(1);
            return;
        }
        if line.is_empty() {
            return;
        }
        while state.bytes + line.len() > QUEUE_BYTES {
            let Some(old) = state.lines.pop_front() else {
                break;
            };
            state.bytes -= old.len();
            state.dropped = state.dropped.saturating_add(1);
        }
        state.bytes += line.len();
        state.lines.push_back(line.into());
        self.ready.notify_one();
    }
    fn next(&self) -> Box<[u8]> {
        let mut state = self.lock();
        loop {
            if let Some(line) = state.lines.pop_front() {
                state.bytes -= line.len();
                state.writing = true;
                return line;
            }
            state = self.ready.wait(state).unwrap_or_else(|e| e.into_inner());
        }
    }
    fn write_one(
        &self,
        writer: &mut impl Write,
        report: &impl Fn(u64, u64) -> String,
        reported: &mut u64,
    ) {
        let line = self.next();
        // Never hold the queue lock during either write or the flush.
        if writer
            .write_all(&line)
            .and_then(|_| writer.flush())
            .is_err()
        {
            let mut state = self.lock();
            state.dropped = state.dropped.saturating_add(1);
        } else {
            let lost = self.lock().dropped;
            if lost > *reported {
                // This warning needs no queue space. A failed warning is
                // retried only after another successful ordinary write.
                let message = report(lost - *reported, lost);
                if writer
                    .write_all(message.as_bytes())
                    .and_then(|_| writer.flush())
                    .is_ok()
                {
                    *reported = lost;
                }
            }
        }
        let mut state = self.lock();
        state.writing = false;
        if state.lines.is_empty() {
            self.drained.notify_all();
        }
    }

    fn drain(&self) {
        let _result = self
            .drained
            .wait_timeout_while(self.lock(), EXIT_WAIT, |state| {
                state.writing || !state.lines.is_empty()
            });
    }
}

pub(crate) fn diagnostic(line: &str) {
    OUTPUT
        .get_or_init(|| {
            let queue = Arc::new(Queue::default());
            let worker = queue.clone();
            if std::thread::Builder::new()
                .name("lens-output".to_owned())
                .spawn(move || {
                    let mut stderr = io::stderr();
                    let mut reported = 0;
                    loop {
                        worker.write_one(&mut stderr, &recovery, &mut reported);
                    }
                })
                .is_err()
            {
                queue.lock().unavailable = true;
            }
            queue
        })
        .push(line.as_bytes());
}

fn recovery(dropped: u64, total: u64) -> String {
    format!("Lens log output resumed dropped={dropped} total={total}\n")
}

pub(crate) fn dropped() -> u64 {
    OUTPUT.get().map_or(0, |queue| queue.lock().dropped)
}

// Only drain the shared queue. Other embedded listeners may still be active.
pub(crate) struct Drain;
impl Drop for Drain {
    fn drop(&mut self) {
        if let Some(queue) = OUTPUT.get() {
            queue.drain();
        }
    }
}
#[cfg(test)]
#[tokio::test]
async fn telemetry_profile_unread_stderr() {
    use std::{
        env,
        process::{Command, Stdio},
        time::Instant,
    };
    const CHILD: &str = "PROFILE_UNREAD_STDERR_CHILD";
    if env::var_os(CHILD).is_some() {
        let config = crate::Config::from_env().unwrap();
        let listener = tokio::net::TcpListener::bind(config.listen).await.unwrap();
        let address = listener.local_addr().unwrap();
        let (stop, shutdown) = tokio::sync::oneshot::channel();
        let service = tokio::spawn(async move {
            crate::serve_with(listener, &config, async move {
                let _ = shutdown.await;
            })
            .await
            .unwrap();
        });
        let get = |path| crate::test_http::request(address, "GET", path, None);
        assert_eq!(get("/healthz").await.status, 204);
        let line = format!("{}\n", "x".repeat(32 * 1024));
        for _ in 0..96 {
            diagnostic(&line);
        }
        assert_eq!(get("/healthz").await.status, 204);
        let metrics = get("/metrics").await;
        assert_eq!(metrics.status, 200);
        let count = metrics
            .body
            .lines()
            .find_map(|line| line.strip_prefix("munarium_lens_log_dropped_lines_total "))
            .unwrap()
            .parse::<u64>()
            .unwrap();
        assert!(count > 0);
        stop.send(()).unwrap();
        service.await.unwrap();
        std::process::exit(42);
    }
    let mut cmd = Command::new(env::current_exe().unwrap());
    cmd.env_clear();
    for name in ["SystemRoot", "TEMP", "TMP", "TMPDIR"] {
        if let Some(value) = env::var_os(name) {
            cmd.env(name, value);
        }
    }
    let mut child = cmd
        .args(["telemetry_profile_unread_stderr", "--nocapture"])
        .env(CHILD, "1")
        .env("LENS_TLS", "disabled")
        .env("LENS_HOST", "127.0.0.1")
        .env("LENS_PORT", "0")
        .env("LENS_RERANKING_BACKEND", "reference")
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert_eq!(status.code(), Some(42));
            break;
        }
        if start.elapsed() > Duration::from_secs(15) {
            let _ = child.kill();
            let _ = child.wait();
            panic!("unread error output held a request or shutdown");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn telemetry_profile_writer_keeps_recent_lines_and_counts_one_gap() {
        let q = Queue::default();
        q.push(&vec![b'x'; QUEUE_BYTES]);
        q.push(b"first\n");
        q.push(&vec![b'x'; QUEUE_BYTES + 1]);
        q.push(b"last\n");
        assert_eq!(q.lock().dropped, 2);
        let mut reported = 0;
        let mut out = Vec::new();
        for _ in 0..2 {
            q.write_one(&mut out, &recovery, &mut reported);
        }
        let bytes = String::from_utf8(out).unwrap();
        let lines: Vec<_> = bytes.lines().collect();
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0], "first");
        assert_eq!(lines[1], "Lens log output resumed dropped=2 total=2");
        assert_eq!(lines[2], "last");
        assert_eq!(reported, 2);
    }

    #[test]
    fn telemetry_profile_writer_counts_errors_and_recovers() {
        let q = Queue::default();
        let mut reported = 0;
        q.push(b"broken\n");
        q.write_one(&mut &mut [0u8; 0][..], &recovery, &mut reported);
        assert_eq!(q.lock().dropped, 1);
        assert_eq!(reported, 0);
        q.push(b"next\n");
        let mut out = Vec::new();
        q.write_one(&mut out, &recovery, &mut reported);
        let text = String::from_utf8(out).unwrap();
        assert!(text.starts_with("next\n"));
        assert!(text.contains("dropped=1 total=1"));
    }
}
