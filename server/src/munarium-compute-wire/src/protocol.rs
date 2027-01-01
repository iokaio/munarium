// SPDX-License-Identifier: Apache-2.0
use crate::{
    canonicalize,
    v1::{done::Outcome, run_request::Frame, FailureKind::*, *},
};
use prost::Message;
use sha2::{Digest, Sha256};
use std::{collections::HashSet, time::Duration};

pub const PROTOCOL_VERSION: u32 = 1;
pub const STANDARD: &str = "standard";
pub const LARGE: &str = "large";
pub const MAX_OPEN_BYTES: usize = 1 << 20;
pub const MAX_CHUNK_BYTES: usize = 1 << 20;
/// One length-delimited frame including its tag and length.
pub const MAX_REQUEST_BYTES: usize = MAX_CHUNK_BYTES + 4;
pub const MAX_REPLY_BYTES: usize = 64 * 1024;
pub const MAX_COLUMNS: usize = 65_536;
pub const ERROR_BYTES: usize = 1024;

/// The engine supplies the measured fuel coefficients. Every worker offers
/// this profile.
pub fn standard_limits(fuel_base: u64, fuel_per_byte: u64) -> Limits {
    Limits {
        profile: STANDARD.to_owned(),
        rows: 100_000,
        table_bytes: 32 << 20,
        program_bytes: 8 << 10,
        output_bytes: 32 << 10,
        sandbox_bytes: 128 << 20,
        process_bytes: 256 << 20,
        run_millis: 10_000,
        request_millis: 15_000,
        slots: 2,
        fuel_base,
        fuel_per_byte,
        error_bytes: ERROR_BYTES as u64,
    }
}

/// Offered only by a worker whose operator turned on the large setting. The
/// limits that are not listed here are those of the standard profile.
pub fn large_limits(fuel_base: u64, fuel_per_byte: u64) -> Limits {
    Limits {
        profile: LARGE.to_owned(),
        rows: 1_000_000,
        table_bytes: 256 << 20,
        sandbox_bytes: 512 << 20,
        process_bytes: 1 << 30,
        run_millis: 30_000,
        request_millis: 45_000,
        slots: 1,
        ..standard_limits(fuel_base, fuel_per_byte)
    }
}

fn named_limits(profile: &str) -> Option<Limits> {
    match profile {
        STANDARD => Some(standard_limits(0, 0)),
        LARGE => Some(large_limits(0, 0)),
        _ => None,
    }
}

impl Failure {
    pub fn new(kind: FailureKind, reason: &str, message: &str) -> Self {
        Self {
            kind: kind.into(),
            reason: reason.into(),
            message: message[..message.floor_char_boundary(ERROR_BYTES)].into(),
            ..Self::default()
        }
    }
    pub fn limited(kind: FailureKind, limit: &str) -> Self {
        Self {
            limit: limit.into(),
            ..Self::new(kind, "limit", "Compute limit exceeded.")
        }
    }
    pub fn valid(&self) -> bool {
        self.kind() != Unspecified
            && self.message.len() <= ERROR_BYTES
            && self.line != Some(0)
            && self.column != Some(0)
            && (self.kind() != ProgramLimit || !self.limit.is_empty())
            && [&self.limit, &self.reason].iter().all(|s| {
                s.len() <= 64
                    && s.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            })
    }
}
fn transfer(reason: &str) -> Failure {
    Failure::new(ComputeUnavailable, reason, "Compute transfer failed.")
}
fn invalid(reason: &str) -> Failure {
    Failure::new(InvalidInput, reason, "Invalid compute request.")
}

/// Use this check in describe as well, with the maximum encoded run metadata.
pub fn validate_columns(o: &Open) -> Result<(), Failure> {
    if o.columns.is_empty() || o.columns.len() > MAX_COLUMNS || o.encoded_len() > MAX_OPEN_BYTES {
        return Err(Failure::new(
            EvidenceNotComputable,
            "invalid_columns",
            "Column list is empty or too large.",
        ));
    }
    let mut seen = HashSet::new();
    if o.columns.iter().any(|c| !seen.insert(&c.name)) {
        return Err(Failure::new(
            EvidenceNotComputable,
            "duplicate_columns",
            "Duplicate column name.",
        ));
    }
    Ok(())
}

/// For another version, or a profile that this worker does not offer.
pub fn incompatible() -> Failure {
    Failure::new(
        ComputeUnavailable,
        "incompatible",
        "Unsupported version or profile.",
    )
}

/// Checks the limits of the named profile and returns the bounded remaining
/// request budget, measured from call entry. A worker first checks that it
/// offers the profile.
pub fn validate_open(o: &Open) -> Result<Duration, Failure> {
    validate_versioned_open(o, PROTOCOL_VERSION)
}

pub(crate) fn validate_versioned_open(o: &Open, version: u32) -> Result<Duration, Failure> {
    let Some(l) = named_limits(&o.profile).filter(|_| o.protocol_version == version) else {
        return Err(incompatible());
    };
    if o.deadline_ms == 0 {
        return Err(Failure::new(ComputeTimeout, "deadline", "Request expired."));
    }
    if o.table_bytes > l.table_bytes {
        return Err(Failure {
            reason: "table_too_large".into(),
            ..Failure::limited(EvidenceNotComputable, "table_bytes")
        });
    }
    if o.expected_rows.is_some_and(|v| v > l.rows) {
        return Err(Failure {
            reason: "too_many_rows".into(),
            ..Failure::limited(EvidenceNotComputable, "rows")
        });
    }
    if o.program_bytes > l.program_bytes {
        return Err(Failure::limited(ProgramLimit, "program_bytes"));
    }
    if o.output_bytes > l.output_bytes {
        return Err(Failure::limited(ProgramLimit, "output"));
    }
    if o.run_id.is_empty()
        || o.run_id.len() > 256
        || o.program_sha256.len() != 32
        || o.artifact_sha256.len() != 32
        || o.output_bytes == 0
    {
        return Err(invalid("metadata"));
    }
    validate_columns(o)?;
    Ok(Duration::from_millis(
        o.deadline_ms.min(l.request_millis.into()),
    ))
}

/// Only complete, verified input can leave the receiver. No parser runs here.
pub struct Input {
    pub open: Open,
    pub program: Vec<u8>,
    pub table: Vec<u8>,
}
pub struct Upload {
    input: Input,
    table_hash: Sha256,
    program_hash: Sha256,
}
impl Upload {
    pub fn new(open: Open) -> Result<Self, Failure> {
        validate_open(&open)?;
        Ok(Self::from_validated(open))
    }

    pub(crate) fn from_validated(open: Open) -> Self {
        Self {
            input: Input {
                open,
                program: Vec::new(),
                table: Vec::new(),
            },
            table_hash: Sha256::new(),
            program_hash: Sha256::new(),
        }
    }
    /// On error terminate the stream. Never process another frame.
    pub fn push(&mut self, request: RunRequest) -> Result<(), Failure> {
        let i = &mut self.input;
        let (bytes, buffer, len, hash) = match request.frame {
            Some(Frame::Program(bytes)) if i.table.is_empty() => (
                bytes,
                &mut i.program,
                i.open.program_bytes,
                &mut self.program_hash,
            ),
            Some(Frame::Table(bytes)) if i.program.len() as u64 == i.open.program_bytes => (
                bytes,
                &mut i.table,
                i.open.table_bytes,
                &mut self.table_hash,
            ),
            _ => return Err(transfer("frame_order")),
        };
        if bytes.is_empty()
            || bytes.len() > MAX_CHUNK_BYTES
            || buffer.len() + bytes.len() > len as usize
        {
            return Err(transfer("chunk_length"));
        }
        if buffer.is_empty() {
            buffer.reserve_exact(len as usize)
        }
        hash.update(&bytes);
        buffer.extend_from_slice(&bytes);
        Ok(())
    }

    pub fn finish(self) -> Result<Input, Failure> {
        let i = self.input;
        if i.program.len() as u64 != i.open.program_bytes
            || i.table.len() as u64 != i.open.table_bytes
        {
            return Err(transfer("short_input"));
        }
        if self.program_hash.finalize()[..] != i.open.program_sha256 {
            return Err(Failure::new(
                ComputeUnavailable,
                "program_hash_mismatch",
                "Program transfer failed.",
            ));
        }
        if self.table_hash.finalize()[..] != i.open.artifact_sha256 {
            return Err(Failure::new(
                EvidenceHashMismatch,
                "stored_bytes",
                "Stored bytes differ from the manifest.",
            ));
        }
        Ok(i)
    }
}

/// Check a terminal reply before using any result. The caller must also
/// match the worker digest to Admitted and require end-of-stream.
pub fn validate_done(open: &Open, done: &Done) -> Result<(), Failure> {
    let bad = || {
        Failure::new(
            ComputeUnavailable,
            "invalid_reply",
            "Invalid compute reply.",
        )
    };
    if done.worker_sha256.len() != 32 || done.run_micros > done.total_micros {
        return Err(bad());
    }
    match &done.outcome {
        Some(Outcome::Failure(f)) if f.valid() => Ok(()),
        Some(Outcome::CanonicalJson(bytes)) => {
            let Some(limits) = named_limits(&open.profile) else {
                return Err(bad());
            };
            if bytes.len() as u64 > open.output_bytes.min(limits.output_bytes) {
                return Err(Failure::limited(ProgramLimit, "output"));
            }
            if done.rows_read > limits.rows
                || open.expected_rows.is_some_and(|n| n != done.rows_read)
            {
                return Err(Failure::new(
                    EvidenceIncomplete,
                    "row_count_mismatch",
                    "Unexpected row count.",
                ));
            }
            if canonicalize(bytes).is_ok_and(|canonical| canonical == *bytes) {
                Ok(())
            } else {
                Err(bad())
            }
        }
        _ => Err(bad()),
    }
}
