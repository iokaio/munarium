// SPDX-License-Identifier: Apache-2.0
//! One queue per process. Only the writer thread touches standard output.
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
        // Seal the exit diagnostic against eviction by a late producer.
        let mut state = self.lock();
        state.unavailable = true;
        let _result = self.drained.wait_timeout_while(state, EXIT_WAIT, |state| {
            state.writing || !state.lines.is_empty()
        });
    }
}

pub(super) struct Sender(Arc<Queue>);
impl Write for Sender {
    fn write(&mut self, line: &[u8]) -> io::Result<usize> {
        // tracing-subscriber calls write_all once per formatted event.
        self.0.push(line);
        Ok(line.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(super) fn writer(log: &super::Log) -> impl Fn() -> Sender + Send + Sync + 'static {
    let queue = OUTPUT.get_or_init(|| {
        let queue = Arc::new(Queue::default());
        let worker = queue.clone();
        let json = log.json;
        let instance = log.instance.clone();
        if std::thread::Builder::new()
            .name("log-output".to_owned())
            .spawn(move || {
                let mut stdout = io::stdout();
                let mut reported = 0;
                let notice = |lost, total| recovery(json, &instance, lost, total);
                loop {
                    worker.write_one(&mut stdout, &notice, &mut reported);
                }
            })
            .is_err()
        {
            queue.lock().unavailable = true;
        }
        queue
    });
    move || Sender(queue.clone())
}

fn recovery(json: bool, instance: &str, dropped: u64, total: u64) -> String {
    let timestamp = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let code = super::LOG_LOSS;
    let message = "log output resumed after dropping lines";
    if json {
        let line = serde_json::json!({
            "timestamp":timestamp,"level":"WARN","event.name":code,
            "service.name":super::SERVICE,"service.version":env!("CARGO_PKG_VERSION"),
            "service.instance.id":instance,"target":"munarium_logs","message":message,
            "fields":{"dropped":dropped,"total":total}
        });
        format!("{line}\n")
    } else {
        format!("{timestamp} WARN {code} {message} dropped={dropped} total={total}\n")
    }
}

pub(crate) fn dropped() -> u64 {
    OUTPUT.get().map_or(0, |queue| queue.lock().dropped)
}

// Normal shutdown runs the guard. process::exit skips destructors, so
// immediate startup failures use the same bounded drain explicitly.
pub(crate) struct Drain;
impl Drop for Drain {
    fn drop(&mut self) {
        if let Some(queue) = OUTPUT.get() {
            queue.drain();
        }
    }
}
pub(crate) fn exit(code: i32) -> ! {
    drop(Drain);
    std::process::exit(code)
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
            q.write_one(
                &mut out,
                &|lost, total| recovery(true, "test", lost, total),
                &mut reported,
            );
        }
        let bytes = String::from_utf8(out).unwrap();
        let lines: Vec<_> = bytes.lines().collect();
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0], "first");
        let warning: serde_json::Value = serde_json::from_str(lines[1]).unwrap();
        assert_eq!(warning["event.name"], super::super::LOG_LOSS);
        assert_eq!(warning["fields"]["dropped"], 2);
        assert_eq!(warning["fields"]["total"], 2);
        assert_eq!(lines[2], "last");
        assert_eq!(reported, 2);
    }

    #[test]
    fn telemetry_profile_writer_preserves_exit_diagnostic() {
        let q = Queue::default();
        q.push(&vec![b'x'; QUEUE_BYTES]);
        q.push(b"exit diagnostic\n");
        let mut out = Vec::new();
        std::thread::scope(|scope| {
            let handle = scope.spawn(|| q.drain());
            while !q.lock().unavailable {
                std::thread::yield_now();
            }
            q.push(&vec![b'y'; QUEUE_BYTES]);
            q.write_one(
                &mut out,
                &|lost, total| recovery(false, "test", lost, total),
                &mut 0,
            );
            handle.join().unwrap();
        });
        let text = String::from_utf8(out).unwrap();
        assert!(text.starts_with("exit diagnostic\n"));
        assert!(text.contains("dropped=2 total=2"));
    }

    #[test]
    fn telemetry_profile_writer_counts_errors_and_recovers() {
        let q = Queue::default();
        let mut reported = 0;
        let notice = |lost, total| recovery(false, "test", lost, total);
        q.push(b"broken\n");
        q.write_one(&mut &mut [0u8; 0][..], &notice, &mut reported);
        assert_eq!(q.lock().dropped, 1);
        assert_eq!(reported, 0);
        q.push(b"next\n");
        let mut out = Vec::new();
        q.write_one(&mut out, &notice, &mut reported);
        let text = String::from_utf8(out).unwrap();
        assert!(text.starts_with("next\n"));
        assert!(text.contains("dropped=1 total=1"));
    }
}
