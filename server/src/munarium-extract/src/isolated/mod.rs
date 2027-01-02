// SPDX-License-Identifier: Apache-2.0
//! Opt-in PDF text and located workbook extraction in a resource-limited child.
//!
//! `pdf-text@1` parses tenant-supplied PDFs inside the server process. It
//! contains a panic, but not unbounded allocation or a parse that never ends,
//! and a blocking task cannot be cancelled. This profile runs the same parser
//! in a child process instead:
//!
//! - The parent re-executes the server binary it is running (no new runtime
//!   file, no shell, so the distroless musl image keeps working) with the
//!   private role argument [`CHILD_ROLE_ARG`] and an empty environment.
//! - The input goes over stdin with its exact length on the command line; the
//!   output comes back over stdout as one framed result, read up to a cap.
//! - Memory and CPU time are enforced by the operating system: `setrlimit` in
//!   the child on 64-bit Linux, the only production platform. Every other
//!   build, Windows included, is for development and testing only, applies
//!   no OS limit and says so in the identity (`os=none`). This module holds
//!   no `unsafe` code on any platform.
//! - The parent enforces a wall-clock deadline and kills and reaps the child
//!   on timeout, on an output overflow and on cancellation.
//! - A process-wide FIFO admission caps concurrent children; a document that
//!   waits longer than the queue wait is deferred, not parsed.
//!
//! The text of a successful extraction is byte-identical to `pdf-text@1`:
//! the child runs [`PdfTextExtractor`] itself. What differs is which
//! documents succeed, so the profile has its own identity and an index built
//! with it never matches a v1.4 index. The limits are provisional; see
//! `server/docs/design/pdf-isolation-measurements.md`.

use crate::located::{parse_workbook, workbook_failure, Located, WorkbookFormat};
use crate::pdf::{PdfTextExtractor, PDF_MEDIA};
use crate::{
    Budget, Cancellation, Extracted, ExtractionMethod, ExtractionStatus, FailureClass, Layout,
    LineRegion, PageRegions, RegionGap, RegionMissing, TextExtractor,
};
use munarium_core::Result;
use std::collections::VecDeque;
use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
mod linux;
mod workbook_frame;

/// The private role argument. `munarium-server` dispatches on it before it
/// starts its runtime, reads nothing else from its environment, and runs
/// [`run_child`].
pub const CHILD_ROLE_ARG: &str = "__munarium-extract-pdf-text";

/// The extractor id of the isolated profile. Its identity adds the settings.
pub const ISOLATED_ID: &str = "pdf-text-isolated@1";

/// stderr kept for classification and the note; the rest is drained.
const STDERR_CAP: usize = 8 * 1024;
/// Room for the frame header and the note beside the text.
const FRAME_OVERHEAD: usize = 4 * 1024;
/// A child note longer than this is truncated.
const NOTE_CAP: usize = 1024;
const POLL: Duration = Duration::from_millis(5);
const MAGIC: &[u8; 4] = b"MXP1";

/// Child exit codes that mean the deployment, not the document, is at fault.
const EXIT_USAGE: i32 = 64;
const EXIT_LIMITS: i32 = 65;
const EXIT_IO: i32 = 66;

/// The bounds of the isolated profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IsolatedPdfLimits {
    /// OS-enforced memory limit for the child: address space
    /// (`RLIMIT_AS`) on 64-bit Linux, which includes the mapped executable.
    /// Other platforms do not enforce it, apart from refusing an input that
    /// is already larger.
    pub memory_bytes: u64,
    /// OS-enforced CPU time: `RLIMIT_CPU` (user and system time) on 64-bit
    /// Linux. Other platforms do not enforce it; the wall-clock deadline
    /// still bounds the child there.
    pub cpu_seconds: u64,
    /// Parent-enforced deadline from spawn to exit.
    pub wall_clock: Duration,
    /// The largest extracted text accepted, in bytes.
    pub max_output_bytes: usize,
    /// Children allowed to run at once in this process.
    pub max_concurrent: usize,
    /// How long a document may wait for a slot before it is deferred.
    pub queue_wait: Duration,
}

impl IsolatedPdfLimits {
    pub const DEFAULT_PROFILE: Self = Self::profile(true);
    pub const LEGACY_PROFILE: Self = Self::profile(false);

    /// Select defaults for the isolated PDF and workbook worker. The
    /// caller reapplies explicit settings even when the defaults shrink.
    pub fn defaults_for_pool(self, pool: u64) -> Self {
        let input = munarium_limits::Limit::UploadBytes.default_value() as usize;
        if self.reservation(input) as u64 <= pool {
            self
        } else {
            Self::LEGACY_PROFILE
        }
    }

    const fn profile(larger: bool) -> Self {
        use munarium_limits::Limit;
        Self {
            memory_bytes: Limit::PdfMemory.worker_default(larger),
            cpu_seconds: Limit::PdfCpu.worker_default(larger),
            wall_clock: Duration::from_millis(Limit::PdfWall.worker_default(larger)),
            max_output_bytes: Limit::PdfOutput.worker_default(larger) as usize,
            max_concurrent: Limit::PdfWorkers.worker_default(larger) as usize,
            queue_wait: Duration::from_secs(120),
        }
    }

    // The child exits before decoding. Include the input, and the larger of
    // the child plus receiving buffer or the frame plus decoded allocations.
    pub fn reservation(&self, input: usize) -> usize {
        let frame = self.max_output_bytes.saturating_add(FRAME_OVERHEAD);
        self.worker_reservation(input, frame, 4)
    }

    /// Workbook decoding also holds sheet names and a growing cell vector.
    pub fn workbook_reservation(&self, input: usize) -> usize {
        self.worker_reservation(input, self.max_output_bytes, 8)
    }

    fn worker_reservation(&self, input: usize, frame: usize, decode_frames: usize) -> usize {
        let child = usize::try_from(self.memory_bytes).unwrap_or(usize::MAX);
        input.saturating_add(
            child
                .saturating_add(frame.saturating_mul(2))
                .max(frame.saturating_mul(decode_frames)),
        )
    }

    /// Pick slots for full-size uploads. Keep a slot on a small host so
    /// admission can report the exact shortfall for the actual input.
    pub fn worker_count(&self, cpus: usize, pool: u64) -> usize {
        let full = self.reservation(munarium_limits::Limit::UploadBytes.default_value() as usize);
        let fit = usize::try_from(pool).unwrap_or(usize::MAX) / full;
        cpus.min(Self::DEFAULT_PROFILE.max_concurrent)
            .min(fit)
            .max(1)
    }

    pub fn validate(&self) -> std::result::Result<(), String> {
        use munarium_limits::Limit;
        Limit::PdfMemory.check(self.memory_bytes)?;
        Limit::PdfCpu
            .check(self.cpu_seconds)
            .map_err(|e| format!("CPU limit must be at least 1 second: {e}"))?;
        Limit::PdfWall.check(u64::try_from(self.wall_clock.as_millis()).unwrap_or(u64::MAX))?;
        Limit::PdfOutput.check(self.max_output_bytes as u64)?;
        Limit::PdfWorkers.check(self.max_concurrent as u64)
    }

    /// The identity contribution. It covers every setting that decides
    /// whether a document yields text, and the OS mechanism enforcing them,
    /// because a build with no OS limit accepts documents a Linux build
    /// refuses at the same number. Concurrency and queue wait
    /// are scheduling: a deferred document is recorded `deferred` on its
    /// source, not silently indexed differently.
    pub fn identity(&self) -> String {
        format!(
            "{ISOLATED_ID}{{os={};mem_bytes={};cpu_s={};wall_ms={};out_bytes={}}}",
            os_limits(),
            self.memory_bytes,
            self.cpu_seconds,
            self.wall_clock.as_millis(),
            self.max_output_bytes
        )
    }
}

/// What a build does with a document the isolated profile deferred
/// (`MUNARIUM_PDF_EXTRACTION_DEFERRED`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DeferredPolicy {
    /// The default: the build continues without the document, records it
    /// `deferred` on its source and logs how many it skipped. A rebuild picks
    /// it up.
    #[default]
    Skip,
    /// The build fails at the first deferred document and commits nothing.
    Fail,
}

impl DeferredPolicy {
    pub fn as_str(&self) -> &'static str {
        match self {
            DeferredPolicy::Skip => "skip",
            DeferredPolicy::Fail => "fail",
        }
    }
}

/// How builds treat the isolated profile's refusals (maintainer decision of
/// 20 November 2026). The default is the decided one: over-budget documents
/// are not escalated to paid document intelligence, and deferred documents
/// are skipped.
///
/// Not part of the extractor identity. Neither setting changes what the
/// profile extracts from a document: escalation is the build's choice of a
/// second extractor, which v1.4 never recorded in the identity either, and a
/// deferred document is recorded `deferred` on its source under both
/// settings. Only the isolated profile produces the failure classes these
/// act on, so the inline (v1.4) profile is unaffected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct IsolatedPdfPolicy {
    /// Escalate an over-budget document to a configured document
    /// intelligence provider (`MUNARIUM_PDF_EXTRACTION_ESCALATE_OVER_BUDGET`).
    /// Off by default: a document too large or too slow for the budget is
    /// the document most likely to be expensive to analyze.
    pub escalate_over_budget: bool,
    pub deferred: DeferredPolicy,
}

/// How this platform enforces the memory and CPU limits: `rlimit` on 64-bit
/// Linux, the production platform, and `none` everywhere else. Windows builds
/// are for development and testing only and apply no OS limit.
pub fn os_limits() -> &'static str {
    if workbook_isolation_supported() {
        "rlimit"
    } else {
        "none"
    }
}

pub const fn workbook_isolation_supported() -> bool {
    cfg!(all(target_os = "linux", target_pointer_width = "64"))
}

/// What one isolated extraction cost. Used by the measurement harness and
/// for diagnostics; fields a platform cannot observe are `None`.
#[derive(Debug, Clone, Default)]
pub struct RunReport {
    pub child_pid: Option<u32>,
    /// Time spent waiting for an admission slot.
    pub queued: Duration,
    /// Spawn to reap, including the parent's pipe handling.
    pub elapsed: Duration,
    /// Child CPU time (user + kernel). Not observed on any platform today.
    pub cpu: Option<Duration>,
    /// Child peak memory. Not observed on any platform today.
    pub peak_memory_bytes: Option<u64>,
    /// Bytes read from the child's stdout.
    pub output_bytes: usize,
    /// The child's exit status, when it was reaped.
    pub exit: Option<String>,
}

#[derive(Debug, Clone)]
pub struct IsolatedRun {
    pub extracted: Extracted,
    pub report: RunReport,
}

/// The isolated profile's PDF extractor.
#[derive(Clone)]
pub struct IsolatedPdfExtractor {
    program: PathBuf,
    limits: IsolatedPdfLimits,
    admission: Arc<Admission>,
    identity: String,
}

#[derive(Clone, Copy)]
enum Document {
    Pdf { located: bool },
    Workbook(WorkbookFormat),
}

type AdmittedOutput = (ChildOutput, Option<Box<dyn Send>>);

struct ChildOutput {
    observed: Observed,
    overflow: bool,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

impl IsolatedPdfExtractor {
    /// `program` must be a binary that dispatches [`CHILD_ROLE_ARG`] to
    /// [`run_child`]. In production that is the running server binary.
    pub fn new(program: PathBuf, limits: IsolatedPdfLimits) -> std::result::Result<Self, String> {
        limits.validate()?;
        Ok(Self {
            program,
            identity: limits.identity(),
            admission: Arc::new(Admission::new(limits.max_concurrent)),
            limits,
        })
    }

    /// Re-execute the binary this process is running.
    pub fn from_current_exe(limits: IsolatedPdfLimits) -> std::result::Result<Self, String> {
        let program = std::env::current_exe()
            .map_err(|e| format!("cannot locate the running executable: {e}"))?;
        Self::new(program, limits)
    }

    pub fn limits(&self) -> &IsolatedPdfLimits {
        &self.limits
    }

    /// Children running right now.
    pub fn running(&self) -> usize {
        self.admission.running()
    }

    /// Children that have run at the same time, at most, since construction.
    pub fn peak_running(&self) -> usize {
        self.admission.peak()
    }

    /// Extract one PDF in a child process. Never panics and never fails: every
    /// outcome is an [`Extracted`] with a [`FailureClass`] when it has no text.
    pub fn run(&self, bytes: &[u8], cancel: &Cancellation) -> IsolatedRun {
        self.run_profile(bytes, cancel, false, None)
    }

    fn run_profile(
        &self,
        bytes: &[u8],
        cancel: &Cancellation,
        located: bool,
        memory: Option<&crate::ExtractionMemory>,
    ) -> IsolatedRun {
        let started = Instant::now();
        let mut report = RunReport::default();
        let extracted = match self.run_admitted(
            bytes,
            cancel,
            started,
            &mut report,
            Document::Pdf { located },
            memory.map(|pool| (pool, self.limits.reservation(bytes.len()))),
        ) {
            Ok((output, _memory)) => output.classify(&self.limits),
            Err(extracted) => extracted,
        };
        if extracted.status != ExtractionStatus::Ok {
            tracing::warn!(
                class = extracted.failure.map(|f| f.as_str()).unwrap_or("none"),
                budget = match extracted.failure {
                    Some(FailureClass::OverBudget(b)) => b.as_str(),
                    _ => "",
                },
                status = extracted.status_label(),
                queued_ms = report.queued.as_millis() as u64,
                elapsed_ms = report.elapsed.as_millis() as u64,
                note = extracted.note.as_deref().unwrap_or(""),
                "isolated pdf extraction produced no text"
            );
        }
        IsolatedRun { extracted, report }
    }

    pub(crate) fn run_workbook(
        &self,
        format: WorkbookFormat,
        bytes: &[u8],
        cancel: &Cancellation,
        memory: Option<(&crate::ExtractionMemory, usize)>,
    ) -> Located {
        if !workbook_isolation_supported() {
            return workbook_failure(
                FailureClass::IsolationFailed,
                "spreadsheet_isolation_unavailable",
            );
        }
        let mut report = RunReport::default();
        match self.run_admitted(
            bytes,
            cancel,
            Instant::now(),
            &mut report,
            Document::Workbook(format),
            memory,
        ) {
            Ok((output, _memory)) => output.classify_workbook(&self.limits),
            Err(extracted)
                if matches!(
                    extracted.failure,
                    Some(FailureClass::Deferred | FailureClass::Cancelled)
                ) =>
            {
                crate::located::spreadsheet_admission_failure(extracted)
            }
            Err(extracted) => workbook_worker_failure(extracted.failure),
        }
    }

    fn run_admitted(
        &self,
        bytes: &[u8],
        cancel: &Cancellation,
        started: Instant,
        report: &mut RunReport,
        document: Document,
        memory: Option<(&crate::ExtractionMemory, usize)>,
    ) -> std::result::Result<AdmittedOutput, Extracted> {
        let method = match document {
            Document::Pdf { .. } => ExtractionMethod::PdfTextLayer,
            Document::Workbook(_) => ExtractionMethod::Table,
        };
        if let Some((pool, size)) = memory {
            pool.check(size, method)?;
        }
        // The child must hold the whole document before it parses; one that
        // cannot fit is over budget without spending a process on it.
        if bytes.len() as u64 >= self.limits.memory_bytes {
            return Err(over_budget(
                &self.limits,
                Some(bytes.len() as u64),
                Budget::Input,
                format!(
                    "document is {} bytes; the isolated memory limit is {} bytes",
                    bytes.len(),
                    self.limits.memory_bytes
                ),
            ));
        }
        let _permit = match self.admission.acquire(self.limits.queue_wait, cancel) {
            Ok(permit) => permit,
            Err(Refused::Deferred) => {
                report.queued = started.elapsed();
                return Err(Extracted::failed(
                    ExtractionMethod::PdfTextLayer,
                    FailureClass::Deferred,
                    format!(
                        "deferred: no isolated extraction slot within {} ms ({} running)",
                        self.limits.queue_wait.as_millis(),
                        self.limits.max_concurrent
                    ),
                ));
            }
            Err(Refused::Cancelled) => {
                report.queued = started.elapsed();
                return Err(cancelled());
            }
        };
        // Always take the worker first. The memory wait holds no bytes,
        // and both waits spend one queue deadline. Decode owns the guard.
        let guard = memory
            .map(|(pool, size)| {
                pool.acquire(
                    size,
                    method,
                    self.limits.queue_wait.saturating_sub(started.elapsed()),
                    cancel,
                )
            })
            .transpose()?;
        report.queued = started.elapsed();
        let extracted = self.supervise(bytes, cancel, report, document);
        report.elapsed = started.elapsed().saturating_sub(report.queued);
        extracted.map(|output| (output, guard))
    }

    fn supervise(
        &self,
        bytes: &[u8],
        cancel: &Cancellation,
        report: &mut RunReport,
        document: Document,
    ) -> std::result::Result<ChildOutput, Extracted> {
        let mut cmd = Command::new(&self.program);
        cmd.arg(CHILD_ROLE_ARG)
            .arg(format!("--input-bytes={}", bytes.len()))
            .arg(format!("--memory-bytes={}", self.limits.memory_bytes))
            .arg(format!("--cpu-seconds={}", self.limits.cpu_seconds))
            // Nothing from the server's environment reaches the parser:
            // no credentials, no database URL, no configuration.
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        match document {
            Document::Pdf { located: true } => {
                // The largest result that `drain` keeps. Rectangles that
                // do not fit beside the text are left out by the child.
                let frame = self.limits.max_output_bytes.saturating_add(FRAME_OVERHEAD);
                cmd.arg(format!("--located={frame}"));
            }
            Document::Workbook(format) => {
                cmd.arg(format!("--workbook={}", format.extension()));
            }
            Document::Pdf { located: false } => {}
        }
        let mut child = match cmd.spawn() {
            Ok(child) => child,
            Err(e) => {
                return Err(isolation_failed(format!(
                    "could not start the extraction child: {e}"
                )))
            }
        };
        report.child_pid = Some(child.id());

        let (Some(stdin), Some(stdout), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            kill_and_reap(&mut child);
            return Err(isolation_failed("the extraction child has no pipes"));
        };

        let overflow = AtomicBool::new(false);
        let out_cap = match document {
            Document::Pdf { .. } => self.limits.max_output_bytes.saturating_add(FRAME_OVERHEAD),
            Document::Workbook(_) => self.limits.max_output_bytes,
        };
        let (ending, stdout, stderr) = std::thread::scope(|scope| {
            scope.spawn(move || {
                let mut stdin = stdin;
                // A child that dies early breaks the pipe; that is its exit
                // status to report, not an error here.
                let _ = stdin.write_all(bytes);
            });
            let overflow_ref = &overflow;
            let out = scope.spawn(move || read_capped(stdout, out_cap, overflow_ref));
            let err = scope.spawn(move || read_prefix(stderr, STDERR_CAP));
            let ending = watch(&mut child, self.limits.wall_clock, cancel, &overflow);
            (
                ending,
                out.join().unwrap_or_default(),
                err.join().unwrap_or_default(),
            )
        });
        report.output_bytes = stdout.len();
        report.exit = ending.status().map(|s| s.to_string());

        Ok(ChildOutput {
            observed: ending.observed(),
            overflow: overflow.load(Ordering::SeqCst),
            stdout,
            stderr,
        })
    }
}

impl ChildOutput {
    fn classify(&self, limits: &IsolatedPdfLimits) -> Extracted {
        classify(
            &self.observed,
            self.overflow,
            &self.stdout,
            &self.stderr,
            limits,
        )
    }

    fn classify_workbook(&self, limits: &IsolatedPdfLimits) -> Located {
        if self.overflow || !matches!(self.observed, Observed::Exited { success: true, .. }) {
            return workbook_worker_failure(self.classify(limits).failure);
        }
        match workbook_frame::decode(&self.stdout) {
            Ok(workbook_frame::Frame::Workbook(located)) => located,
            Ok(workbook_frame::Frame::OverMemory) => {
                workbook_worker_failure(Some(FailureClass::OverBudget(Budget::Memory)))
            }
            Err(_) => workbook_worker_failure(Some(FailureClass::IsolationFailed)),
        }
    }
}

fn workbook_worker_failure(class: Option<FailureClass>) -> Located {
    // A caught parser failure arrives in a valid workbook frame. An abnormal
    // exit without a frame means supervision lost the worker.
    let (class, gap) = match class {
        Some(class @ FailureClass::OverBudget(_)) => (class, "spreadsheet_over_budget"),
        Some(FailureClass::Deferred) => (FailureClass::Deferred, "spreadsheet_deferred"),
        Some(FailureClass::Cancelled) => (FailureClass::Cancelled, "spreadsheet_cancelled"),
        _ => (
            FailureClass::IsolationFailed,
            "spreadsheet_isolation_failed",
        ),
    };
    workbook_failure(class, gap)
}

impl TextExtractor for IsolatedPdfExtractor {
    fn media_types(&self) -> &[&str] {
        &[PDF_MEDIA]
    }

    fn id(&self) -> &'static str {
        ISOLATED_ID
    }

    fn identity(&self) -> String {
        self.identity.clone()
    }

    fn reuse_identity(&self) -> String {
        format!(
            "{};wall_ns={};slots={};wait_ns={}",
            self.identity,
            self.limits.wall_clock.as_nanos(),
            self.limits.max_concurrent,
            self.limits.queue_wait.as_nanos(),
        )
    }

    fn extract(&self, bytes: &[u8]) -> Result<Extracted> {
        Ok(self.run(bytes, &Cancellation::new()).extracted)
    }

    fn extract_cancellable(&self, bytes: &[u8], cancel: &Cancellation) -> Result<Extracted> {
        Ok(self.run(bytes, cancel).extracted)
    }

    fn extract_located(&self, bytes: &[u8], cancel: &Cancellation) -> Result<Extracted> {
        Ok(self.run_profile(bytes, cancel, true, None).extracted)
    }

    fn extract_admitted(
        &self,
        bytes: &[u8],
        cancel: &Cancellation,
        located: bool,
        memory: Option<&crate::ExtractionMemory>,
        _wait: Duration,
    ) -> Result<Extracted> {
        Ok(self.run_profile(bytes, cancel, located, memory).extracted)
    }
}

// ---------------------------------------------------------------------------
// supervision
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kill {
    Deadline,
    Cancelled,
    Output,
}

enum Ending {
    Exited(ExitStatus),
    Killed(Kill, Option<ExitStatus>),
    WaitFailed(String),
}

impl Ending {
    fn status(&self) -> Option<ExitStatus> {
        match self {
            Ending::Exited(s) => Some(*s),
            Ending::Killed(_, s) => *s,
            Ending::WaitFailed(_) => None,
        }
    }

    fn observed(&self) -> Observed {
        match self {
            Ending::Exited(status) => Observed::Exited {
                success: status.success(),
                code: status.code(),
                signal: signal_of(status),
                display: status.to_string(),
            },
            Ending::Killed(kill, _) => Observed::Killed(*kill),
            Ending::WaitFailed(e) => Observed::WaitFailed(e.clone()),
        }
    }
}

#[cfg(unix)]
fn signal_of(status: &ExitStatus) -> Option<i32> {
    std::os::unix::process::ExitStatusExt::signal(status)
}

#[cfg(not(unix))]
fn signal_of(_status: &ExitStatus) -> Option<i32> {
    None
}

/// Wait for the child, killing it on the deadline, on cancellation or when
/// its output overflows. Every path that returns has reaped the child.
fn watch(
    child: &mut Child,
    wall_clock: Duration,
    cancel: &Cancellation,
    overflow: &AtomicBool,
) -> Ending {
    let deadline = Instant::now() + wall_clock;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ending::Exited(status),
            Ok(None) => {}
            Err(e) => {
                kill_and_reap(child);
                return Ending::WaitFailed(e.to_string());
            }
        }
        let kill = if cancel.is_cancelled() {
            Some(Kill::Cancelled)
        } else if overflow.load(Ordering::SeqCst) {
            Some(Kill::Output)
        } else if Instant::now() >= deadline {
            Some(Kill::Deadline)
        } else {
            None
        };
        if let Some(kill) = kill {
            let status = kill_and_reap(child);
            return Ending::Killed(kill, status);
        }
        std::thread::sleep(POLL);
    }
}

fn kill_and_reap(child: &mut Child) -> Option<ExitStatus> {
    // Kill fails only when the child already exited; the wait reaps it in
    // either case, so no zombie or orphan outlives this call.
    let _ = child.kill();
    child.wait().ok()
}

/// Read at most `cap` bytes. Past the cap, flag the overflow and stop
/// reading; the watcher then kills the child.
fn read_capped(mut from: impl Read, cap: usize, overflow: &AtomicBool) -> Vec<u8> {
    let mut out = Vec::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        match from.read(&mut buf) {
            Ok(0) | Err(_) => return out,
            Ok(n) => {
                if out.len() + n > cap {
                    overflow.store(true, Ordering::SeqCst);
                    return out;
                }
                out.extend_from_slice(&buf[..n]);
            }
        }
    }
}

/// Keep the first `cap` bytes and drain the rest, so a chatty child never
/// blocks on a full stderr pipe.
fn read_prefix(mut from: impl Read, cap: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let mut buf = [0u8; 8 * 1024];
    loop {
        match from.read(&mut buf) {
            Ok(0) | Err(_) => return out,
            Ok(n) => {
                let room = cap.saturating_sub(out.len());
                out.extend_from_slice(&buf[..n.min(room)]);
            }
        }
    }
}

/// What the parent observed, separated from `ExitStatus` so classification
/// is a pure function the tests can drive on every platform.
#[derive(Debug, Clone)]
enum Observed {
    Exited {
        success: bool,
        code: Option<i32>,
        signal: Option<i32>,
        display: String,
    },
    Killed(Kill),
    WaitFailed(String),
}

const SIGKILL: i32 = 9;
const SIGXCPU: i32 = 24;

fn classify(
    observed: &Observed,
    overflow: bool,
    stdout: &[u8],
    stderr: &[u8],
    limits: &IsolatedPdfLimits,
) -> Extracted {
    if overflow {
        return over_budget(
            limits,
            None,
            Budget::Output,
            format!(
                "extracted text exceeded the {} byte output cap",
                limits.max_output_bytes
            ),
        );
    }
    let stderr = String::from_utf8_lossy(stderr);
    match observed {
        Observed::Killed(Kill::Cancelled) => cancelled(),
        Observed::Killed(Kill::Output) => over_budget(
            limits,
            None,
            Budget::Output,
            format!(
                "extracted text exceeded the {} byte output cap",
                limits.max_output_bytes
            ),
        ),
        Observed::Killed(Kill::Deadline) => over_budget(
            limits,
            None,
            Budget::WallClock,
            format!(
                "extraction did not finish within {} ms",
                limits.wall_clock.as_millis()
            ),
        ),
        Observed::WaitFailed(e) => isolation_failed(format!("waiting for the child failed: {e}")),
        Observed::Exited { success: true, .. } => match decode(stdout) {
            Ok(Frame::Text { ref text, .. } | Frame::Located { ref text, .. })
                if text.len() > limits.max_output_bytes =>
            {
                over_budget(
                    limits,
                    Some(text.len() as u64),
                    Budget::Output,
                    "PDF text exceeded the output limit",
                )
            }
            Ok(Frame::Text { status, note, text }) => Extracted {
                text,
                status,
                method: ExtractionMethod::PdfTextLayer,
                pages: Vec::new(),
                layout: Layout::None,
                note,
                failure: None,
            },
            Ok(Frame::Located {
                text,
                pages,
                partial,
                regions,
            }) => {
                let note = partial.then(|| crate::pdf::page_failure_note(pages.len()));
                let regions = regions.unwrap_or_else(|| {
                    PageRegions::missing(text.len(), RegionMissing::TooManyLines)
                });
                let mut result = Extracted::ok(text, ExtractionMethod::PdfTextLayer, pages);
                result.layout = Layout::Measured(Box::new(regions));
                result.note = note;
                result
            }
            Ok(Frame::Parser(message)) => Extracted::failed(
                ExtractionMethod::PdfTextLayer,
                FailureClass::ParserFailed,
                format!("{ISOLATED_ID} failed: {message}"),
            ),
            Ok(Frame::OverMemory) => over_budget(
                limits,
                None,
                Budget::Memory,
                format!(
                    "the document did not fit the {} byte memory limit",
                    limits.memory_bytes
                ),
            ),
            Err(e) => isolation_failed(format!("unreadable result from the child: {e}")),
        },
        Observed::Exited {
            code,
            signal,
            display,
            ..
        } => {
            // Rust's allocation-failure handler prints this before aborting;
            // it is how the Linux address-space limit surfaces.
            if stderr.contains("memory allocation of") {
                return over_budget(
                    limits,
                    None,
                    Budget::Memory,
                    format!(
                        "the parser exceeded the {} byte memory limit",
                        limits.memory_bytes
                    ),
                );
            }
            if *signal == Some(SIGXCPU) {
                return over_budget(
                    limits,
                    None,
                    Budget::Cpu,
                    format!(
                        "the parser exceeded the {} second CPU limit",
                        limits.cpu_seconds
                    ),
                );
            }
            if *signal == Some(SIGKILL) {
                // Not sent by the parent (that path is `Killed`), and the
                // hard CPU limit sits above the SIGXCPU soft limit, so this
                // is the system reclaiming memory.
                return over_budget(
                    limits,
                    None,
                    Budget::Memory,
                    "the parser was killed by the system (memory pressure)",
                );
            }
            if matches!(code, Some(EXIT_USAGE | EXIT_LIMITS | EXIT_IO)) {
                return isolation_failed(format!(
                    "the extraction child refused to run ({display}): {}",
                    first_line(&stderr)
                ));
            }
            Extracted::failed(
                ExtractionMethod::PdfTextLayer,
                FailureClass::ParserFailed,
                format!(
                    "{ISOLATED_ID} failed: the parser process ended abnormally ({display}): {}",
                    first_line(&stderr)
                ),
            )
        }
    }
}

fn first_line(s: &str) -> String {
    s.lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .chars()
        .take(300)
        .collect()
}

fn over_budget(
    limits: &IsolatedPdfLimits,
    received: Option<u64>,
    budget: Budget,
    note: impl Into<String>,
) -> Extracted {
    use munarium_limits::Limit;
    let (id, bound) = match budget {
        Budget::Input | Budget::Memory => (Limit::PdfMemory, limits.memory_bytes),
        Budget::Cpu => (Limit::PdfCpu, limits.cpu_seconds),
        Budget::WallClock => (
            Limit::PdfWall,
            u64::try_from(limits.wall_clock.as_millis()).unwrap_or(u64::MAX),
        ),
        Budget::Output => (Limit::PdfOutput, limits.max_output_bytes as u64),
    };
    let detail = id.refusal(bound, received);
    Extracted::failed(
        ExtractionMethod::PdfTextLayer,
        FailureClass::OverBudget(budget),
        format!(
            "over budget ({}): {detail}. {}",
            budget.as_str(),
            note.into()
        ),
    )
}

fn cancelled() -> Extracted {
    Extracted::failed(
        ExtractionMethod::PdfTextLayer,
        FailureClass::Cancelled,
        "cancelled: the build stopped before extraction finished",
    )
}

fn isolation_failed(note: impl Into<String>) -> Extracted {
    Extracted::failed(
        ExtractionMethod::PdfTextLayer,
        FailureClass::IsolationFailed,
        note,
    )
}

// ---------------------------------------------------------------------------
// admission
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Refused {
    Deferred,
    Cancelled,
}

#[derive(Default)]
struct AdmissionState {
    running: usize,
    peak: usize,
    next_ticket: u64,
    waiting: VecDeque<u64>,
}

/// A FIFO counting semaphore with a bounded wait and cancellation.
struct Admission {
    capacity: usize,
    state: Mutex<AdmissionState>,
    changed: Condvar,
    running: AtomicUsize,
}

struct Permit<'a>(&'a Admission);

impl Drop for Permit<'_> {
    fn drop(&mut self) {
        let mut state = self.0.lock();
        state.running = state.running.saturating_sub(1);
        self.0.running.store(state.running, Ordering::SeqCst);
        drop(state);
        self.0.changed.notify_all();
    }
}

impl Admission {
    fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            state: Mutex::new(AdmissionState::default()),
            changed: Condvar::new(),
            running: AtomicUsize::new(0),
        }
    }

    fn lock(&self) -> MutexGuard<'_, AdmissionState> {
        // The state is counters only; a poisoned lock still holds them.
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn running(&self) -> usize {
        self.running.load(Ordering::SeqCst)
    }

    fn peak(&self) -> usize {
        self.lock().peak
    }

    fn acquire(
        &self,
        wait: Duration,
        cancel: &Cancellation,
    ) -> std::result::Result<Permit<'_>, Refused> {
        let deadline = Instant::now() + wait;
        let mut state = self.lock();
        let ticket = state.next_ticket;
        state.next_ticket += 1;
        state.waiting.push_back(ticket);
        loop {
            if state.waiting.front() == Some(&ticket) && state.running < self.capacity {
                state.waiting.pop_front();
                state.running += 1;
                state.peak = state.peak.max(state.running);
                self.running.store(state.running, Ordering::SeqCst);
                drop(state);
                // The next ticket may also fit.
                self.changed.notify_all();
                return Ok(Permit(self));
            }
            let now = Instant::now();
            let refused = if cancel.is_cancelled() {
                Some(Refused::Cancelled)
            } else if now >= deadline {
                Some(Refused::Deferred)
            } else {
                None
            };
            if let Some(refused) = refused {
                state.waiting.retain(|t| *t != ticket);
                drop(state);
                self.changed.notify_all();
                return Err(refused);
            }
            // Short slices so a cancellation is noticed promptly.
            let slice = (deadline - now).min(Duration::from_millis(20));
            state = self
                .changed
                .wait_timeout(state, slice)
                .map(|(guard, _)| guard)
                .unwrap_or_else(|e| e.into_inner().0);
        }
    }
}

// ---------------------------------------------------------------------------
// the child protocol
// ---------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq)]
enum Frame {
    Text {
        status: ExtractionStatus,
        note: Option<String>,
        text: String,
    },
    Located {
        partial: bool,
        text: String,
        pages: Vec<crate::PageSpan>,
        /// `None` when they did not fit into the result.
        regions: Option<PageRegions>,
    },
    Parser(String),
    OverMemory,
}

fn encode(frame: &Frame) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(MAGIC);
    match frame {
        Frame::Text { status, note, text } => {
            out.push(b'T');
            out.push(if *status == ExtractionStatus::Ok {
                b'o'
            } else {
                b'e'
            });
            let note = note.as_deref().map(|n| truncate(n, NOTE_CAP));
            match note {
                Some(n) => {
                    out.push(1);
                    out.extend_from_slice(&(n.len() as u32).to_le_bytes());
                    out.extend_from_slice(n.as_bytes());
                }
                None => out.push(0),
            }
            out.extend_from_slice(&(text.len() as u64).to_le_bytes());
            out.extend_from_slice(text.as_bytes());
        }
        Frame::Parser(message) => {
            out.push(b'P');
            let m = truncate(message, NOTE_CAP);
            out.extend_from_slice(&(m.len() as u32).to_le_bytes());
            out.extend_from_slice(m.as_bytes());
        }
        Frame::Located {
            text,
            pages,
            partial,
            regions,
        } => {
            out.push(match (partial, regions) {
                (false, None) => b'L',
                (true, None) => b'I',
                (false, Some(_)) => b'R',
                (true, Some(_)) => b'S',
            });
            out.extend_from_slice(&(text.len() as u64).to_le_bytes());
            out.extend_from_slice(text.as_bytes());
            if let Some(regions) = regions {
                out.extend_from_slice(&(regions.lines.len() as u64).to_le_bytes());
                for line in &regions.lines {
                    for value in <[u32; 7]>::from(*line) {
                        out.extend_from_slice(&value.to_le_bytes());
                    }
                }
                out.extend_from_slice(&(regions.cuts.len() as u64).to_le_bytes());
                for cut in &regions.cuts {
                    out.extend_from_slice(&cut.to_le_bytes());
                }
                out.extend_from_slice(&(regions.gaps.len() as u64).to_le_bytes());
                for gap in &regions.gaps {
                    out.extend_from_slice(&gap.start.to_le_bytes());
                    out.extend_from_slice(&gap.end.to_le_bytes());
                    out.push(gap.reason as u8);
                }
            }
            for page in pages {
                out.extend_from_slice(&(page.number as u64).to_le_bytes());
                out.extend_from_slice(&(page.start as u64).to_le_bytes());
                out.extend_from_slice(&(page.end as u64).to_le_bytes());
            }
        }
        Frame::OverMemory => out.push(b'M'),
    }
    out
}

fn truncate(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn decode(bytes: &[u8]) -> std::result::Result<Frame, String> {
    let mut r = Cursor { bytes, at: 0 };
    if r.take(4)? != MAGIC {
        return Err("missing frame header".into());
    }
    let frame = match r.byte()? {
        b'T' => {
            let status = match r.byte()? {
                b'o' => ExtractionStatus::Ok,
                b'e' => ExtractionStatus::Empty,
                other => return Err(format!("unknown status byte {other}")),
            };
            let note = match r.byte()? {
                0 => None,
                1 => {
                    let n = r.u32()? as usize;
                    Some(r.utf8(n)?)
                }
                other => return Err(format!("unknown note flag {other}")),
            };
            let n = usize::try_from(r.u64()?).map_err(|_| "text length overflows")?;
            let text = r.utf8(n)?;
            Frame::Text { status, note, text }
        }
        b'P' => {
            let n = r.u32()? as usize;
            Frame::Parser(r.utf8(n)?)
        }
        kind @ (b'L' | b'I' | b'R' | b'S') => {
            let len = usize::try_from(r.u64()?).map_err(|_| "text length overflows")?;
            let text = r.utf8(len)?;
            let regions = match kind {
                b'R' | b'S' => Some(decode_regions(&mut r, &text)?),
                _ => None,
            };
            let mut pages = Vec::new();
            let mut previous_end = 0;
            while r.at < bytes.len() {
                let number = usize::try_from(r.u64()?).map_err(|_| "page number overflows")?;
                let start = usize::try_from(r.u64()?).map_err(|_| "page start overflows")?;
                let end = usize::try_from(r.u64()?).map_err(|_| "page end overflows")?;
                if number != pages.len() + 1
                    || start < previous_end
                    || text.get(start..end).is_none()
                {
                    return Err("invalid extracted PDF page span".into());
                }
                pages.push(crate::PageSpan { number, start, end });
                previous_end = end;
            }
            if pages.is_empty() || previous_end != text.len() {
                return Err("located PDF frame omits pages".into());
            }
            Frame::Located {
                text,
                pages,
                partial: matches!(kind, b'I' | b'S'),
                regions,
            }
        }
        b'M' => Frame::OverMemory,
        other => return Err(format!("unknown frame kind {other}")),
    };
    if r.at != bytes.len() {
        return Err("trailing bytes after the frame".into());
    }
    Ok(frame)
}

fn decode_regions(r: &mut Cursor<'_>, text: &str) -> std::result::Result<PageRegions, String> {
    let invalid = || String::from("invalid rectangle in a PDF frame");
    let mut regions = PageRegions::default();
    for _ in 0..r.u64()? {
        let mut values = [0; 7];
        for value in &mut values {
            *value = r.u32()?;
        }
        regions.lines.push(LineRegion::from(values));
    }
    for _ in 0..r.u64()? {
        regions.cuts.push(r.u16()?);
    }
    for _ in 0..r.u64()? {
        let (start, end, reason) = (r.u32()?, r.u32()?, r.byte()?);
        let reason = *RegionMissing::ALL
            .get(usize::from(reason))
            .ok_or_else(invalid)?;
        regions.gaps.push(RegionGap { start, end, reason });
    }
    if !regions.fits(text) {
        return Err(invalid());
    }
    regions.lines.shrink_to_fit();
    regions.cuts.shrink_to_fit();
    regions.gaps.shrink_to_fit();
    Ok(regions)
}

/// Bytes of a located result. Without its rectangles it may be smaller.
fn located_bytes(text: &str, pages: &[crate::PageSpan], regions: &PageRegions) -> usize {
    const FIXED: usize = MAGIC.len() + 1 + 4 * size_of::<u64>();
    FIXED
        + text.len()
        + 24 * pages.len()
        + 28 * regions.lines.len()
        + 2 * regions.cuts.len()
        + 9 * regions.gaps.len()
}

struct Cursor<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Cursor<'a> {
    fn take(&mut self, n: usize) -> std::result::Result<&'a [u8], String> {
        let end = self
            .at
            .checked_add(n)
            .filter(|end| *end <= self.bytes.len())
            .ok_or("truncated frame")?;
        let out = &self.bytes[self.at..end];
        self.at = end;
        Ok(out)
    }

    fn byte(&mut self) -> std::result::Result<u8, String> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> std::result::Result<u16, String> {
        let mut b = [0u8; 2];
        b.copy_from_slice(self.take(2)?);
        Ok(u16::from_le_bytes(b))
    }

    fn u32(&mut self) -> std::result::Result<u32, String> {
        let mut b = [0u8; 4];
        b.copy_from_slice(self.take(4)?);
        Ok(u32::from_le_bytes(b))
    }

    fn u64(&mut self) -> std::result::Result<u64, String> {
        let mut b = [0u8; 8];
        b.copy_from_slice(self.take(8)?);
        Ok(u64::from_le_bytes(b))
    }

    fn utf8(&mut self, n: usize) -> std::result::Result<String, String> {
        String::from_utf8(self.take(n)?.to_vec()).map_err(|_| "text is not UTF-8".into())
    }
}

#[derive(Debug, PartialEq, Eq)]
struct ChildArgs {
    input_bytes: usize,
    memory_bytes: u64,
    cpu_seconds: u64,
    /// The largest result in bytes, for a located extraction.
    located: Option<usize>,
    workbook: Option<WorkbookFormat>,
}

impl ChildArgs {
    fn parse(args: &[OsString]) -> std::result::Result<Self, String> {
        let mut input_bytes = None;
        let mut memory_bytes = None;
        let mut cpu_seconds = None;
        let mut located = None;
        let mut workbook = None;
        for arg in args {
            let arg = arg.to_str().ok_or("arguments must be UTF-8")?;
            let (key, value) = arg
                .split_once('=')
                .ok_or_else(|| format!("unexpected argument '{arg}'"))?;
            if key == "--workbook" {
                if workbook.is_some() {
                    return Err("duplicate workbook mode".into());
                }
                workbook =
                    Some(WorkbookFormat::from_extension(value).ok_or("unknown workbook format")?);
                continue;
            }
            let n: u64 = value
                .parse()
                .map_err(|_| format!("{key} must be a number"))?;
            match key {
                "--input-bytes" => {
                    input_bytes = Some(usize::try_from(n).map_err(|_| "input too large")?)
                }
                "--memory-bytes" => memory_bytes = Some(n),
                "--cpu-seconds" => cpu_seconds = Some(n),
                "--located" => {
                    located = Some(usize::try_from(n).map_err(|_| "output limit too large")?)
                }
                _ => return Err(format!("unexpected argument '{key}'")),
            }
        }
        if located.is_some() && workbook.is_some() {
            return Err("conflicting extraction modes".into());
        }
        Ok(Self {
            input_bytes: input_bytes.ok_or("--input-bytes is required")?,
            memory_bytes: memory_bytes.ok_or("--memory-bytes is required")?,
            cpu_seconds: cpu_seconds.ok_or("--cpu-seconds is required")?,
            located,
            workbook,
        })
    }
}

/// The child role. `args` are the arguments after [`CHILD_ROLE_ARG`].
/// Returns the process exit code. Writes exactly one frame to stdout when it
/// returns 0.
pub fn run_child(args: &[OsString]) -> i32 {
    let args = match ChildArgs::parse(args) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("extraction child: {e}");
            return EXIT_USAGE;
        }
    };
    if args.workbook.is_some() && !workbook_isolation_supported() {
        eprintln!("extraction child: workbook isolation requires OS memory and CPU limits");
        return EXIT_LIMITS;
    }
    // Limits first: nothing below runs without them.
    #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
    if let Err(e) = linux::apply(args.memory_bytes, args.cpu_seconds) {
        eprintln!("extraction child: could not apply limits: {e}");
        return EXIT_LIMITS;
    }

    let input = match read_input(args.input_bytes) {
        Ok(input) => input,
        Err(e) => {
            eprintln!("extraction child: reading input: {e}");
            return EXIT_IO;
        }
    };
    if let Some(format) = args.workbook {
        let result = match input {
            Some(input) => {
                let located = parse_workbook(format, &input);
                let mut out = std::io::BufWriter::new(std::io::stdout().lock());
                match located {
                    Ok(value) => workbook_frame::write(&mut out, &value),
                    Err(crate::workbook::Issue::Exceeded(id, received)) => {
                        workbook_frame::write_limit(&mut out, id, received)
                    }
                    Err(_) => Err(std::io::ErrorKind::InvalidData.into()),
                }
                .and_then(|()| out.flush())
            }
            None => {
                let mut out = std::io::stdout().lock();
                workbook_frame::write_over_memory(&mut out).and_then(|()| out.flush())
            }
        };
        return if result.is_ok() { 0 } else { EXIT_IO };
    }

    let frame = match input {
        Some(input) => match match args.located {
            Some(output) => PdfTextExtractor.extract_measured(&input, &Cancellation::new(), output),
            None => PdfTextExtractor.extract(&input),
        } {
            Ok(e) if !e.pages.is_empty() => Frame::Located {
                partial: e.note.is_some(),
                regions: match e.layout {
                    Layout::Measured(regions)
                        if args.located.is_some_and(|limit| {
                            located_bytes(&e.text, &e.pages, &regions) <= limit
                        }) =>
                    {
                        Some(*regions)
                    }
                    _ => None,
                },
                text: e.text,
                pages: e.pages,
            },
            Ok(e) => Frame::Text {
                status: e.status,
                note: e.note,
                text: e.text,
            },
            Err(e) => Frame::Parser(e.to_string()),
        },
        None => Frame::OverMemory,
    };
    let mut out = std::io::stdout().lock();
    if out
        .write_all(&encode(&frame))
        .and_then(|()| out.flush())
        .is_err()
    {
        return EXIT_IO;
    }
    0
}

/// `None` when the input cannot be allocated under the memory limit.
fn read_input(len: usize) -> std::io::Result<Option<Vec<u8>>> {
    let mut input = Vec::new();
    if input.try_reserve_exact(len).is_err() {
        return Ok(None);
    }
    input.resize(len, 0);
    std::io::stdin().lock().read_exact(&mut input)?;
    Ok(Some(input))
}

#[cfg(test)]
mod tests;
