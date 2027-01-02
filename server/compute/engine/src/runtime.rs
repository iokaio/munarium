// SPDX-License-Identifier: Apache-2.0
use super::*;
use munarium_core::evidence_csv::{calendar::Calendar, index_csv_with_calendar, CsvIndexError};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::sync::{mpsc, Mutex};
use std::time::{Duration, Instant};
use wasmtime::{Engine, Instance, Memory, Module, Store, Trap, TypedFunc};

struct Prepared {
    request: mpsc::SyncSender<(Input, Calendar)>,
    executor: std::thread::JoinHandle<(Outcome, Calendar)>,
}

static CHILD: Mutex<Option<Prepared>> = Mutex::new(None);

struct Child {
    profile: &'static Profile,
    start: Instant,
    store: Store<()>,
    memory: Memory,
    allocate: TypedFunc<u32, u32>,
    execute: TypedFunc<u32, ()>,
    response: usize,
    timer: mpsc::SyncSender<Duration>,
}

pub(super) fn prepare(profile: &'static Profile) -> Result<(), Failure> {
    let start = Instant::now();
    process::restrict(profile)?;
    let mut slot = CHILD.lock().map_err(|_| unavailable())?;
    let engine =
        Engine::new(&config::settings(profile.sandbox_bytes)).map_err(|_| unavailable())?;
    let artifact: &[u8] = if *profile == STANDARD {
        include_bytes!(concat!(env!("OUT_DIR"), "/guest.cwasm"))
    } else {
        include_bytes!(concat!(env!("OUT_DIR"), "/guest-large.cwasm"))
    };
    // SAFETY: only an artifact compiled by our own build.rs from the
    // repository's pinned guest with the identical Wasmtime version and
    // settings is deserialized. There is no runtime path or caller input.
    let module = unsafe { Module::deserialize(&engine, artifact) }.map_err(|_| unavailable())?;
    if module.imports().next().is_some() {
        return Err(unavailable());
    }
    let mut store = Store::new(&engine, ());
    store.set_epoch_deadline(1);
    store.set_fuel(BASE_FUEL).map_err(|_| unavailable())?;
    let instance = Instance::new(&mut store, &module, &[]).map_err(|_| unavailable())?;
    let memory = instance
        .get_memory(&mut store, "memory")
        .ok_or_else(unavailable)?;
    if memory.data_size(&store) as u64 != profile.sandbox_bytes
        || memory.ty(&store).maximum() != Some(profile.sandbox_bytes / 65536)
    {
        return Err(unavailable());
    }
    // Fault in all linear memory before accepting requests, preserving data segments.
    for page in memory.data_mut(&mut store).chunks_mut(4096) {
        page[0] = std::hint::black_box(page[0]);
    }
    instance
        .get_typed_func::<(), ()>(&mut store, "_initialize")
        .and_then(|f| f.call(&mut store, ()))
        .map_err(|_| unavailable())?;
    let response = instance
        .get_typed_func::<(), u32>(&mut store, "response")
        .and_then(|f| f.call(&mut store, ()))
        .map_err(|_| unavailable())? as usize;
    let allocate = instance
        .get_typed_func(&mut store, "allocate")
        .map_err(|_| unavailable())?;
    let execute = instance
        .get_typed_func(&mut store, "execute")
        .map_err(|_| unavailable())?;
    // Thread creation can return before libc has initialized the new thread.
    // Wait for both Rust closures before installing the process-wide filter.
    let (ready, started) = mpsc::sync_channel(2);
    let clock_ready = ready.clone();
    let (timer, receiver) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .stack_size(256 * 1024)
        .spawn(move || {
            if clock_ready.send(()).is_err() {
                return;
            }
            drop(clock_ready);
            if let Ok(delay) = receiver.recv() {
                std::thread::sleep(delay);
                engine.increment_epoch();
            }
        })
        .map_err(|_| unavailable())?;
    let child = Child {
        profile,
        start,
        store,
        memory,
        allocate,
        execute,
        response,
        timer,
    };
    // The application stack must exceed Wasmtime's 8 MiB limit. Create the
    // thread before TSYNC, and publish its one request channel only afterwards.
    let (request, incoming) = mpsc::sync_channel(1);
    let executor = std::thread::Builder::new()
        .stack_size(12 * 1024 * 1024)
        .spawn(move || {
            if ready.send(()).is_err() {
                return (refused(), Calendar::default());
            }
            drop(ready);
            match incoming.recv() {
                Ok((input, mut dates)) => (execute_once(child, input, &mut dates), dates),
                Err(_) => (refused(), Calendar::default()),
            }
        })
        .map_err(|_| unavailable())?;
    for _ in 0..2 {
        let remaining = Duration::from_millis(profile.deadline_ms).saturating_sub(start.elapsed());
        wait_for_start(&started, remaining)?;
    }
    process::install()?;
    *slot = Some(Prepared { request, executor });
    Ok(())
}

fn wait_for_start(ready: &mpsc::Receiver<()>, remaining: Duration) -> Result<(), Failure> {
    if remaining.is_zero() {
        return Err(unavailable());
    }
    ready.recv_timeout(remaining).map_err(|_| unavailable())
}

#[cfg(test)]
#[test]
fn stalled_thread_is_a_worker_failure() {
    let (_still_starting, ready) = mpsc::sync_channel(1);
    assert!(matches!(
        wait_for_start(&ready, Duration::from_millis(1)),
        Err(Failure {
            kind: FailureKind::ComputeUnavailable,
            ..
        })
    ));
}

fn failure(
    kind: FailureKind,
    message: &str,
    reason: Option<Reason>,
    limit: Option<Limit>,
) -> Failure {
    Failure {
        kind,
        message: message.to_owned(),
        reason,
        limit,
        line: None,
        column: None,
    }
}

fn limited(limit: Limit, message: &str) -> Failure {
    failure(FailureKind::ProgramLimit, message, None, Some(limit))
}

fn fault() -> Failure {
    failure(
        FailureKind::ComputeUnavailable,
        "The engine could not finish the run",
        Some(Reason::EngineFault),
        None,
    )
}

fn timeout() -> Failure {
    failure(
        FailureKind::ComputeTimeout,
        "Compute deadline reached",
        None,
        None,
    )
}

fn refused() -> Outcome {
    Outcome {
        result: Err(unavailable()),
        fuel_used: 0,
        peak_memory_bytes: 0,
        rows_read: 0,
    }
}

pub(super) fn run(input: Input, calendar: Calendar) -> (Outcome, Calendar) {
    let Some(prepared) = CHILD.lock().ok().and_then(|mut slot| slot.take()) else {
        return (refused(), Calendar::default());
    };
    if prepared.request.send((input, calendar)).is_err() {
        return (refused(), Calendar::default());
    }
    prepared
        .executor
        .join()
        .unwrap_or_else(|_| (refused(), Calendar::default()))
}

fn execute_once(mut child: Child, input: Input, dates: &mut Calendar) -> Outcome {
    let mut out = refused();
    out.peak_memory_bytes = child.profile.sandbox_bytes;
    let deadline = Duration::from_millis(input.limits.deadline_ms.min(child.profile.deadline_ms));
    let remaining = deadline.saturating_sub(child.start.elapsed());
    if remaining.is_zero() {
        out.result = Err(timeout());
        return out;
    }
    if child.timer.send(remaining).is_err() {
        return out;
    }
    let budget =
        BASE_FUEL + FUEL_PER_BYTE * child.profile.table_bytes.min(input.table.len() as u64);
    if child.store.set_fuel(budget).is_err() {
        return out;
    }
    out.result = child.eval(input, &mut out.rows_read, dates);
    out.fuel_used = budget.saturating_sub(child.store.get_fuel().unwrap_or(0));
    if child.start.elapsed() >= deadline {
        out.result = Err(timeout());
    }
    out
}

impl Child {
    fn eval(
        &mut self,
        input: Input,
        rows: &mut u64,
        dates: &mut Calendar,
    ) -> Result<Vec<u8>, Failure> {
        use FailureKind::*;
        let Input {
            table,
            program,
            artifact_sha256,
            program_sha256,
            expected_rows,
            columns,
            limits,
        } = input;
        if table.len() as u64 > self.profile.table_bytes {
            return Err(failure(
                EvidenceNotComputable,
                &format!("Table exceeds {} MiB", self.profile.table_bytes >> 20),
                Some(Reason::TableTooLarge),
                Some(Limit::TableBytes),
            ));
        }
        if expected_rows.is_some_and(|n| n > self.profile.rows) {
            return Err(too_many_rows(self.profile));
        }
        if program.len() > MAX_PROGRAM_BYTES as usize {
            return Err(limited(Limit::ProgramBytes, "Program exceeds 8192 bytes"));
        }
        if Sha256::digest(&table)[..] != artifact_sha256 {
            return Err(failure(
                EvidenceHashMismatch,
                "Stored bytes differ from the manifest",
                None,
                None,
            ));
        }
        if Sha256::digest(program.as_bytes())[..] != program_sha256 {
            return Err(failure(
                ComputeUnavailable,
                "Program transfer failed",
                Some(Reason::ProgramHashMismatch),
                None,
            ));
        }
        if columns.is_empty()
            || columns.len() > MAX_COLUMNS as usize
            || columns.iter().map(|c| c.name.len()).sum::<usize>()
                > munarium_compute_wire::MAX_OPEN_BYTES
        {
            return Err(failure(
                EvidenceNotComputable,
                "Invalid column list",
                Some(Reason::InvalidColumns),
                None,
            ));
        }
        let names: Vec<_> = columns.iter().map(|c| c.name.as_str()).collect();
        if names.iter().collect::<BTreeSet<_>>().len() != names.len() {
            return Err(failure(
                EvidenceNotComputable,
                "Duplicate column names",
                Some(Reason::DuplicateColumns),
                None,
            ));
        }
        let (text, offsets) =
            index_csv_with_calendar(table, &names, self.profile.rows as usize, dates).map_err(
                |e| match e {
                    CsvIndexError::Malformed => failure(
                        EvidenceNotComputable,
                        "Malformed CSV",
                        Some(Reason::MalformedCsv),
                        None,
                    ),
                    CsvIndexError::HeaderMismatch => failure(
                        EvidenceIncomplete,
                        "Header differs from the manifest",
                        Some(Reason::HeaderMismatch),
                        None,
                    ),
                    CsvIndexError::TooManyRows => too_many_rows(self.profile),
                },
            )?;
        *rows = (offsets.len() - 1) as u64;
        if expected_rows.is_some_and(|n| n != *rows) {
            return Err(failure(
                EvidenceIncomplete,
                "Row count differs from the manifest",
                Some(Reason::RowCountMismatch),
                None,
            ));
        }
        let mut meta = Vec::with_capacity(12 + offsets.len() * 4);
        for word in [*rows as u32, names.len() as u32, program.len() as u32]
            .into_iter()
            .chain(offsets)
        {
            meta.extend(word.to_le_bytes());
        }
        for name in names {
            meta.extend((name.len() as u32).to_le_bytes());
            meta.extend(name.as_bytes());
        }
        meta.extend(program.as_bytes());
        meta.push(0);
        let ptr = self
            .allocate
            .call(&mut self.store, (meta.len() + text.len()) as u32)
            .map_err(|_| fault())?;
        if ptr == 0 {
            return Err(limited(Limit::Memory, "Insufficient guest memory"));
        }
        self.memory
            .write(&mut self.store, ptr as usize, &meta)
            .map_err(|_| fault())?;
        self.memory
            .write(&mut self.store, ptr as usize + meta.len(), text.as_bytes())
            .map_err(|_| fault())?;
        drop(text);
        drop(meta);
        let call = self.execute.call(&mut self.store, ptr);
        if let Err(e) = &call {
            match e.downcast_ref::<Trap>() {
                Some(Trap::OutOfFuel) => {
                    return Err(limited(Limit::Work, "Program exhausted its work budget"))
                }
                Some(Trap::Interrupt) => return Err(timeout()),
                Some(Trap::StackOverflow) => {
                    return Err(limited(Limit::Memory, "Call depth exceeded"))
                }
                Some(Trap::UnreachableCodeReached) => (),
                _ => return Err(fault()),
            }
        }
        let mut header = [0u8; 16];
        self.memory
            .read(&self.store, self.response, &mut header)
            .map_err(|_| fault())?;
        let [status, line, column, len] = std::array::from_fn(|i| {
            let p = 4 * i;
            u32::from_le_bytes([header[p], header[p + 1], header[p + 2], header[p + 3]])
        });
        if call.is_err() && status < 3 {
            return Err(fault());
        }
        if len > MAX_OUTPUT_BYTES {
            return Err(fault());
        }
        let mut data = vec![0; len as usize];
        self.memory
            .read(&self.store, self.response + 16, &mut data)
            .map_err(|_| fault())?;
        let invalid = || failure(ProgramFailed, "Expected a finite JSON value", None, None);
        match status {
            0 => {
                let bytes = munarium_compute_wire::canonicalize(&data).map_err(|_| {
                    if surrogate(&data) {
                        let text = "Result text contains an unpaired surrogate";
                        return failure(ProgramFailed, text, None, None);
                    }
                    invalid()
                })?;
                if bytes.len() > limits.output_bytes.min(MAX_OUTPUT_BYTES) as usize {
                    return Err(limited(Limit::Output, "Result exceeds output limit"));
                }
                Ok(bytes)
            }
            1 | 2 => {
                let mut message = String::from_utf8_lossy(&data).into_owned();
                if message.is_empty()
                    || message.len() > MAX_ERROR_BYTES.min(limits.output_bytes) as usize
                {
                    message = if status == 1 {
                        "Invalid program"
                    } else {
                        "Program threw an exception"
                    }
                    .into();
                }
                Err(Failure {
                    kind: if status == 1 {
                        ProgramInvalid
                    } else {
                        ProgramFailed
                    },
                    line: (line != 0).then_some(line),
                    column: (column != 0).then_some(column),
                    message,
                    reason: None,
                    limit: None,
                })
            }
            3 => Err(limited(Limit::Output, "Result exceeds output limit")),
            4 => Err(limited(Limit::Memory, "Program exhausted guest memory")),
            5 => Err(limited(Limit::Memory, "Call depth exceeded")),
            6 => Err(invalid()),
            7 => Err(failure(ProgramFailed, "JSON depth exceeds 64", None, None)),
            _ => Err(fault()),
        }
    }
}

/// The guest writes a pair as UTF-8. It escapes only a surrogate without its
/// partner, which no UTF-8 text can hold.
fn surrogate(json: &[u8]) -> bool {
    let mut rest = json;
    while let Some(at) = rest.iter().position(|b| *b == b'\\') {
        if let Some([b'u', b'd' | b'D', b'8'..=b'9' | b'a'..=b'f' | b'A'..=b'F', ..]) =
            rest.get(at + 1..)
        {
            return true;
        }
        rest = rest.get(at + 2..).unwrap_or_default();
    }
    false
}

#[cfg(test)]
#[test]
fn only_an_escape_is_a_surrogate() {
    for (json, found) in [
        (r#""\ud800""#, true),
        (r#"{"a\\\udfff":1}"#, true),
        (r#""\\ud800""#, false),
        (r#""\ud7ff \n\"""#, false),
        (r#""\"#, false),
    ] {
        assert_eq!(surrogate(json.as_bytes()), found, "{json}");
    }
}

fn too_many_rows(profile: &Profile) -> Failure {
    failure(
        FailureKind::EvidenceNotComputable,
        &format!("Table exceeds {} rows", profile.rows),
        Some(Reason::TooManyRows),
        Some(Limit::Rows),
    )
}
