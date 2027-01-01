// SPDX-License-Identifier: Apache-2.0
//! Synchronous child entry. No async runtime, TLS configuration or logger.
use munarium_compute_wire::{
    v1::{done::Outcome, Done, Failure, FailureKind, Open},
    MAX_OPEN_BYTES, MAX_REPLY_BYTES,
};
use prost::Message;
use std::io::{self, Read, Write};

pub fn run(profile: &str) -> io::Result<()> {
    let profile = engine::Profile::named(profile).ok_or(io::ErrorKind::InvalidInput)?;
    #[cfg(not(feature = "test-engine"))]
    engine::prepare_process(profile).map_err(|_| io::ErrorKind::Unsupported)?;
    let mut stdin = io::stdin().lock();
    let mut length = [0; 4];
    stdin.read_exact(&mut length)?;
    let n = u32::from_be_bytes(length) as usize;
    if n > MAX_OPEN_BYTES {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut header = vec![0; n];
    stdin.read_exact(&mut header)?;
    let open = Open::decode(&header[..]).map_err(|_| io::ErrorKind::InvalidData)?;
    // This process was prepared for one profile and runs no other.
    if open.profile != profile.name
        || open.table_bytes > profile.table_bytes
        || open.program_bytes > u64::from(engine::MAX_PROGRAM_BYTES)
        || open.output_bytes > u64::from(engine::MAX_OUTPUT_BYTES)
        || open.columns.len() > engine::MAX_COLUMNS as usize
    {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut program = vec![0; open.program_bytes as usize];
    let mut table = vec![0; open.table_bytes as usize];
    stdin.read_exact(&mut program)?;
    stdin.read_exact(&mut table)?;
    drop(stdin);
    let Ok(program) = String::from_utf8(program) else {
        return respond(Done {
            outcome: Some(Outcome::Failure(Failure::new(
                FailureKind::ProgramInvalid,
                "encoding",
                "Program is not UTF-8.",
            ))),
            ..Default::default()
        });
    };
    #[cfg(not(feature = "test-engine"))]
    let calendar = engine::Calendar::new(&open.date_columns)
        .filter(|_| {
            open.date_columns
                .iter()
                .all(|&id| (id as usize) < open.columns.len())
        })
        .ok_or(io::ErrorKind::InvalidData)?;
    let input = engine::Input {
        program,
        table,
        artifact_sha256: open
            .artifact_sha256
            .try_into()
            .map_err(|_| io::ErrorKind::InvalidData)?,
        program_sha256: open
            .program_sha256
            .try_into()
            .map_err(|_| io::ErrorKind::InvalidData)?,
        columns: open
            .columns
            .into_iter()
            .map(|c| engine::Column {
                name: c.name,
                nullable: c.nullable,
            })
            .collect(),
        expected_rows: open.expected_rows,
        limits: engine::Limits {
            output_bytes: open.output_bytes as u32,
            deadline_ms: open.deadline_ms.min(profile.deadline_ms),
        },
    };
    #[cfg(not(feature = "test-engine"))]
    let (answer, calendar) = engine::run_with_calendar(input, calendar);
    #[cfg(not(feature = "test-engine"))]
    let dates = if answer.result.is_ok() {
        use munarium_compute_wire::v1::{CalendarYear, DateCoverage};
        calendar
            .into_columns()
            .into_iter()
            .map(|c| DateCoverage {
                column: c.column,
                missing: c.missing,
                invalid: c.invalid,
                overflow: c.overflow,
                years: c
                    .years
                    .into_iter()
                    .map(|(year, months)| CalendarYear {
                        year,
                        months: months.into(),
                    })
                    .collect(),
            })
            .collect()
    } else {
        Vec::new()
    };
    #[cfg(feature = "test-engine")]
    let dates = Vec::new();
    #[cfg(feature = "test-engine")]
    let answer = stand_in(input, profile);
    respond(Done {
        dates,
        outcome: Some(match answer.result {
            Ok(json) => Outcome::CanonicalJson(json),
            Err(e) => Outcome::Failure(convert(e)),
        }),
        fuel_used: answer.fuel_used,
        // Only the parent can report a process-wide peak after exec.
        rows_read: answer.rows_read,
        ..Default::default()
    })
}

fn respond(done: Done) -> io::Result<()> {
    if done.encoded_len() > MAX_REPLY_BYTES {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut out = io::stdout().lock();
    out.write_all(&(done.encoded_len() as u32).to_be_bytes())?;
    out.write_all(&done.encode_to_vec())?;
    out.flush()?;
    let _ = io::stdin().read(&mut [0])?;
    Ok(())
}

fn convert(e: engine::Failure) -> Failure {
    use engine::FailureKind as K;
    let kind = match e.kind {
        K::EvidenceHashMismatch => FailureKind::EvidenceHashMismatch,
        K::EvidenceNotComputable => FailureKind::EvidenceNotComputable,
        K::EvidenceIncomplete => FailureKind::EvidenceIncomplete,
        K::ProgramInvalid => FailureKind::ProgramInvalid,
        K::ProgramFailed => FailureKind::ProgramFailed,
        K::ProgramLimit => FailureKind::ProgramLimit,
        K::ComputeTimeout => FailureKind::ComputeTimeout,
        K::ComputeUnavailable => FailureKind::ComputeUnavailable,
    };
    Failure {
        limit: e
            .limit
            .map(engine::Limit::as_str)
            .unwrap_or_default()
            .into(),
        line: e.line,
        column: e.column,
        ..Failure::new(
            kind,
            e.reason.map(engine::Reason::as_str).unwrap_or_default(),
            &e.message,
        )
    }
}

// Compiled only into the debug test executable. Never interpret the input.
#[cfg(feature = "test-engine")]
fn stand_in(i: engine::Input, profile: &engine::Profile) -> engine::Outcome {
    use std::{thread::sleep, time::Duration};
    let json = match i.program.as_str() {
        "block" => {
            sleep(Duration::from_secs(60));
            b"null".to_vec()
        }
        "exit" => std::process::exit(1),
        "empty" => std::process::exit(0),
        "after_response" => {
            let _ = respond(Done {
                outcome: Some(Outcome::CanonicalJson(b"1".to_vec())),
                ..Default::default()
            });
            unsafe {
                libc::raise(libc::SIGKILL);
            }
            std::process::exit(1)
        }
        "broken" => {
            let _ = io::stdout().write_all(&[0xff]);
            std::process::exit(0)
        }
        "excess" => {
            let _ = io::stdout().write_all(&vec![0; MAX_REPLY_BYTES + 1]);
            std::process::exit(0)
        }
        "hold" => {
            sleep(Duration::from_millis(750));
            i.table
        }
        "limits" => {
            let mut fixed = true;
            for (resource, bytes) in [
                (libc::RLIMIT_DATA, profile.process_bytes),
                (libc::RLIMIT_CORE, 0),
                (libc::RLIMIT_STACK, 8 << 20),
            ] {
                let mut limit = libc::rlimit {
                    rlim_cur: 0,
                    rlim_max: 0,
                };
                // The isolated child runs unprivileged, like the shipping image.
                fixed &= unsafe { libc::getrlimit(resource, &mut limit) } == 0
                    && limit.rlim_cur == bytes
                    && limit.rlim_max == bytes;
                limit.rlim_max = bytes + 1;
                fixed &= unsafe { libc::setrlimit(resource, &limit) } != 0;
            }
            fixed.to_string().into_bytes()
        }
        "memory" => {
            let v = vec![7u8; profile.process_bytes as usize - (20 << 20)];
            let mut extra = Vec::<u8>::new();
            let denied = extra.try_reserve_exact(32 << 20).is_err();
            sleep(Duration::from_millis(300));
            std::hint::black_box(&v);
            denied.to_string().into_bytes()
        }
        "tables" => {
            // Each 2 MiB of addresses costs a page table of 4 KiB.
            let len = (profile.process_bytes as usize + (32 << 20)) * 512;
            // SAFETY: a new mapping of this process, read within its length.
            unsafe {
                let start = libc::mmap(
                    std::ptr::null_mut(),
                    len,
                    libc::PROT_READ,
                    libc::MAP_ANONYMOUS | libc::MAP_PRIVATE | libc::MAP_NORESERVE,
                    -1,
                    0,
                );
                assert_ne!(start, libc::MAP_FAILED);
                for page in (0..len).step_by(2 << 20) {
                    start.cast::<u8>().add(page).read_volatile();
                }
            }
            sleep(Duration::from_millis(300));
            b"true".to_vec()
        }
        "descendant" => {
            // Keep one group member alive after its leader exits, with no
            // pipes keeping the RPC open.
            unsafe {
                let pid = libc::fork();
                if pid == 0 {
                    for fd in 0..3 {
                        libc::close(fd);
                    }
                    libc::sleep(60);
                    libc::_exit(0);
                }
                pid.to_string().into_bytes()
            }
        }
        "stranger" => {
            // Leave a process outside the run's group for the worker to
            // inherit. Stay long enough for the test to see its ID.
            unsafe {
                if libc::fork() == 0 {
                    libc::setsid();
                    for fd in 0..3 {
                        libc::close(fd);
                    }
                    libc::sleep(60);
                    libc::_exit(0);
                }
            }
            sleep(Duration::from_millis(300));
            b"1".to_vec()
        }
        "check" => {
            let clean = std::env::vars_os().count() == 0
                && (3..1024).all(|fd| unsafe { libc::fcntl(fd, libc::F_GETFD) } < 0);
            clean.to_string().into_bytes()
        }
        "fail" => {
            return engine::Outcome {
                result: Err(engine::Failure {
                    kind: engine::FailureKind::ProgramFailed,
                    reason: None,
                    limit: None,
                    message: "sensitive-failure".into(),
                    line: Some(2),
                    column: Some(3),
                }),
                fuel_used: 7,
                peak_memory_bytes: 100,
                rows_read: 0,
            }
        }
        _ => i.table,
    };
    engine::Outcome {
        result: Ok(json),
        fuel_used: 123,
        peak_memory_bytes: 456,
        rows_read: i.expected_rows.unwrap_or(0),
    }
}
