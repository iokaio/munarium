// SPDX-License-Identifier: Apache-2.0
//! Synchronous engine for a single disposable compute process.
//! The supervisor starts the child with an empty environment and pipes.
//! The child calls prepare_process before reading input, then run once.

pub const MAX_ROWS: u64 = 100_000;
pub const MAX_TABLE_BYTES: u64 = 32 * 1024 * 1024;
pub const MAX_PROGRAM_BYTES: u32 = 8192;
pub const MAX_OUTPUT_BYTES: u32 = 32 * 1024;
pub const MAX_ERROR_BYTES: u32 = 1024;
pub const MAX_DEPTH: u32 = 64;
pub const MAX_COLUMNS: u32 = 65_536;
pub const SANDBOX_BYTES: u64 = 128 * 1024 * 1024;
pub const PROCESS_BYTES: u64 = 256 * 1024 * 1024;
pub const MAX_DEADLINE_MS: u64 = 10_000;

/// The limits that differ between the two settings. All others are common.
#[derive(Debug, Eq, PartialEq)]
pub struct Profile {
    pub name: &'static str,
    pub rows: u64,
    pub table_bytes: u64,
    /// Fixed when the guest is built.
    pub sandbox_bytes: u64,
    pub process_bytes: u64,
    /// Address space of the process, used or not. Runs took up to 382 MiB of
    /// it, and large ones 938 MiB.
    pub address_bytes: u64,
    pub deadline_ms: u64,
}
pub static STANDARD: Profile = Profile {
    name: munarium_compute_wire::STANDARD,
    rows: MAX_ROWS,
    table_bytes: MAX_TABLE_BYTES,
    sandbox_bytes: SANDBOX_BYTES,
    process_bytes: PROCESS_BYTES,
    address_bytes: 1024 * 1024 * 1024,
    deadline_ms: MAX_DEADLINE_MS,
};
pub static LARGE: Profile = Profile {
    name: munarium_compute_wire::LARGE,
    rows: 1_000_000,
    table_bytes: 256 * 1024 * 1024,
    sandbox_bytes: 512 * 1024 * 1024,
    process_bytes: 1024 * 1024 * 1024,
    address_bytes: 2048 * 1024 * 1024,
    deadline_ms: 30_000,
};

impl Profile {
    pub fn named(name: &str) -> Option<&'static Self> {
        [&STANDARD, &LARGE].into_iter().find(|p| p.name == name)
    }
}

// Calibrated for the standard profile. See the engine trial.
pub const BASE_FUEL: u64 = 1_000_000_000;
pub const FUEL_PER_BYTE: u64 = 256;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Limit {
    Work,
    /// Includes call stack exhaustion.
    Memory,
    Output,
    Rows,
    TableBytes,
    ProgramBytes,
}

impl Limit {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Work => "work",
            Self::Memory => "memory",
            Self::Output => "output",
            Self::Rows => "rows",
            Self::TableBytes => "table_bytes",
            Self::ProgramBytes => "program_bytes",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Reason {
    TableTooLarge,
    TooManyRows,
    InvalidColumns,
    DuplicateColumns,
    MalformedCsv,
    HeaderMismatch,
    RowCountMismatch,
    /// ComputeUnavailable due to a program transfer error.
    ProgramHashMismatch,
    /// An internal fault occurred after starting execution.
    EngineFault,
}

impl Reason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::TableTooLarge => "table_too_large",
            Self::TooManyRows => "too_many_rows",
            Self::InvalidColumns => "invalid_columns",
            Self::DuplicateColumns => "duplicate_columns",
            Self::MalformedCsv => "malformed_csv",
            Self::HeaderMismatch => "header_mismatch",
            Self::RowCountMismatch => "row_count_mismatch",
            Self::ProgramHashMismatch => "program_hash_mismatch",
            Self::EngineFault => "engine_fault",
        }
    }
}

/// Raw SHA-256 digests refer to the bytes as received, without normalization.
pub struct Input {
    pub table: Vec<u8>,
    pub program: String,
    pub artifact_sha256: [u8; 32],
    pub program_sha256: [u8; 32],
    pub expected_rows: Option<u64>,
    pub columns: Vec<Column>,
    pub limits: Limits,
}

pub struct Column {
    pub name: String,
    /// Manifest metadata. An unquoted empty cell is always null.
    pub nullable: bool,
}

/// The caller may shorten these limits. The profile sets hard ceilings.
#[derive(Clone, Copy)]
pub struct Limits {
    pub output_bytes: u32,
    pub deadline_ms: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            output_bytes: MAX_OUTPUT_BYTES,
            deadline_ms: MAX_DEADLINE_MS,
        }
    }
}

pub struct Outcome {
    /// On success, the complete RFC 8785 value in UTF-8.
    pub result: Result<Vec<u8>, Failure>,
    pub fuel_used: u64,
    /// Fixed linear memory allocated in advance, or zero before preparation.
    /// The supervisor measures process RSS separately.
    pub peak_memory_bytes: u64,
    /// Data records parsed, excluding the header.
    pub rows_read: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FailureKind {
    EvidenceHashMismatch,
    EvidenceNotComputable,
    EvidenceIncomplete,
    ProgramInvalid,
    ProgramFailed,
    ProgramLimit,
    ComputeTimeout,
    ComputeUnavailable,
}

pub struct Failure {
    pub kind: FailureKind,
    pub limit: Option<Limit>,
    pub reason: Option<Reason>,
    pub message: String,
    /// One-based locations in the submitted source, when known.
    pub line: Option<u32>,
    pub column: Option<u32>,
}

fn unavailable() -> Failure {
    Failure {
        kind: FailureKind::ComputeUnavailable,
        limit: None,
        reason: None,
        message: "Compute engine unavailable".into(),
        line: None,
        column: None,
    }
}

/// Load the compiled guest before restricting executable mappings, then
/// install Linux process restrictions before reading the request. Exit on
/// failure. Other platforms and unprepared children cannot run programs.
/// The child then runs under the limits of this profile and no others.
#[cfg(target_os = "linux")]
pub fn prepare_process(profile: &'static Profile) -> Result<(), Failure> {
    runtime::prepare(profile)
}

#[cfg(target_os = "linux")]
mod config;
#[cfg(target_os = "linux")]
mod process;
#[cfg(target_os = "linux")]
mod runtime;

#[cfg(target_os = "linux")]
pub fn run(input: Input) -> Outcome {
    run_with_calendar(input, Default::default()).0
}

#[cfg(target_os = "linux")]
pub use munarium_core::evidence_csv::calendar::Calendar;

#[cfg(target_os = "linux")]
pub fn run_with_calendar(input: Input, calendar: Calendar) -> (Outcome, Calendar) {
    runtime::run(input, calendar)
}

#[cfg(not(target_os = "linux"))]
pub fn prepare_process(_profile: &'static Profile) -> Result<(), Failure> {
    Err(unavailable())
}

#[cfg(not(target_os = "linux"))]
pub fn run(_input: Input) -> Outcome {
    Outcome {
        result: Err(unavailable()),
        fuel_used: 0,
        peak_memory_bytes: 0,
        rows_read: 0,
    }
}
