// SPDX-License-Identifier: Apache-2.0
//! A detached run task owns both the process group and the admission
//! permit. Cancellation only changes the outcome, never cleanup ownership.
use crate::{expired, metrics::Metrics, unavailable};
use munarium_compute_wire::{
    v1::{Done, Failure, FailureKind},
    Input, MAX_REPLY_BYTES,
};
use prost::Message;
use std::{
    io,
    process::Stdio,
    sync::atomic::{AtomicU64, Ordering::Relaxed},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::{Child, Command},
    time::{sleep, sleep_until, Instant},
};

pub fn prepare_parent() -> io::Result<()> {
    let disabled = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    if unsafe { libc::setrlimit(libc::RLIMIT_CORE, &disabled) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // Adopt orphaned group members both as PID 1 and under an init process.
    if unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // Every cleanup relies on this list. Without it a remaining process
    // would go unnoticed, so do not serve at all.
    if let Err(e) = std::fs::read_to_string(own_children()) {
        tracing::error!("the kernel does not list child processes");
        return Err(e);
    }
    Ok(())
}

fn own_children() -> std::path::PathBuf {
    #[cfg(feature = "test-engine")]
    if let Some(path) = std::env::var_os("COMPUTE_TEST_CHILDREN_FILE") {
        return path.into();
    }
    "/proc/thread-self/children".into()
}

// Serialize spawn/registration, reaping and final inspection, never the
// runs. The engine cannot create processes or change groups. Independently
// verify that the only remaining direct children belong to other active runs.
static LEADERS: std::sync::Mutex<Vec<i32>> = std::sync::Mutex::new(Vec::new());

fn start(profile: &'static engine::Profile) -> io::Result<(Child, i32)> {
    let mut leaders = LEADERS.lock().map_err(|_| io::ErrorKind::Other)?;
    let child = spawn(profile)?;
    let pid = child.id().ok_or(io::ErrorKind::Other)? as i32;
    leaders.push(pid);
    Ok((child, pid))
}
// The caller holds the lock, so no process ID in the list can be reaped and
// reused before it is signalled here.
fn confirm_exit(pid: i32, leaders: &mut Vec<i32>) -> io::Result<()> {
    let mut alone = true;
    for entry in std::fs::read_dir("/proc/self/task")? {
        let path = entry?.path().join("children");
        let children = match std::fs::read_to_string(path) {
            // The thread has ended. Startup proved that the kernel has the file.
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            other => other?,
        };
        for text in children.split_whitespace() {
            let other = text
                .parse::<i32>()
                .map_err(|_| io::ErrorKind::InvalidData)?;
            let group = unsafe { libc::getpgid(other) };
            if group != pid && leaders.contains(&group) {
                // Part of another active run, whose own cleanup ends it.
                continue;
            }
            // Inherited, as process 1 or as subreaper. End and reap it,
            // withhold this result and let a later attempt confirm. One that
            // may not be signalled is reaped once it ends by itself.
            alone = false;
            unsafe {
                libc::kill(other, libc::SIGKILL);
                libc::waitpid(other, std::ptr::null_mut(), libc::WNOHANG);
            }
        }
    }
    if !alone {
        return Err(io::ErrorKind::Other.into());
    }
    leaders.retain(|&p| p != pid);
    Ok(())
}
fn spawn(profile: &'static engine::Profile) -> io::Result<Child> {
    let mut command = Command::new("/proc/self/exe");
    command
        .args(["child", profile.name])
        .env_clear()
        .current_dir("/")
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let parent = std::process::id() as i32;
    // SAFETY: the post-fork hook uses only direct system calls and no locks.
    // CLOEXEC preserves Rust's spawn-error pipe until exec succeeds.
    unsafe {
        command.pre_exec(move || {
            for (resource, ceiling) in [
                (libc::RLIMIT_CORE, 0),
                (libc::RLIMIT_STACK, 8 << 20),
                (libc::RLIMIT_DATA, profile.process_bytes),
            ] {
                let mut bounds = libc::rlimit {
                    rlim_cur: 0,
                    rlim_max: 0,
                };
                if libc::getrlimit(resource, &mut bounds) != 0 {
                    return Err(io::Error::last_os_error());
                }
                // A stricter inherited policy wins. Lock the soft limit too.
                let cap = ceiling.min(bounds.rlim_cur).min(bounds.rlim_max);
                bounds.rlim_cur = cap;
                bounds.rlim_max = cap;
                if libc::setrlimit(resource, &bounds) != 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            // The signal comes when the thread that forks ends, not only the
            // process. Runtime threads last as long as the service does, so
            // never start a run from the blocking pool.
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0) != 0
                || libc::getppid() != parent
                || libc::syscall(
                    libc::SYS_close_range,
                    3u32,
                    u32::MAX,
                    libc::CLOSE_RANGE_CLOEXEC,
                ) != 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    command.spawn()
}

async fn exchange(
    child: &mut Child,
    pid: i32,
    input: &Input,
    peak: &AtomicU64,
) -> io::Result<Done> {
    let mut stdin = child.stdin.take().ok_or(io::ErrorKind::BrokenPipe)?;
    let stdout = child.stdout.take().ok_or(io::ErrorKind::BrokenPipe)?;
    let send = async move {
        let header = input.open.encode_to_vec();
        stdin
            .write_all(&(header.len() as u32).to_be_bytes())
            .await?;
        stdin.write_all(&header).await?;
        stdin.write_all(&input.program).await?;
        stdin.write_all(&input.table).await?;
        Ok::<_, io::Error>(stdin)
    };
    let read = async move {
        let mut stdout = stdout;
        let len = stdout.read_u32().await? as usize;
        if len == 0 || len > MAX_REPLY_BYTES {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut buf = vec![0; len];
        stdout.read_exact(&mut buf).await?;
        Ok::<_, io::Error>((buf, stdout))
    };
    let (stdin, (bytes, mut stdout)) = tokio::try_join!(send, read)?;
    // The child waits for EOF after its reply. Capture VmHWM while its
    // address space is still present, then let it exit.
    observe(pid, peak)?;
    drop(stdin);
    if stdout.read(&mut [0]).await? != 0 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    // Wait without reaping. Keep the leader's PID reserved until the group
    // has been signalled, even when it closed the result pipe before exiting.
    loop {
        {
            let mut status = unsafe { std::mem::zeroed::<libc::siginfo_t>() };
            if unsafe {
                libc::waitid(
                    libc::P_PID,
                    pid as u32,
                    &mut status,
                    libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
                )
            } != 0
            {
                return Err(io::Error::last_os_error());
            }
            if unsafe { status.si_pid() } == pid {
                break;
            }
        }
        sleep(Duration::from_millis(1)).await;
    }
    Done::decode(&bytes[..]).map_err(|_| io::ErrorKind::InvalidData.into())
}

// The engine sets hard limits before input. Check process high-water usage
// independently as well, including allocations outside the sandbox.
fn observe(pid: i32, peak: &AtomicU64) -> io::Result<()> {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status"))?;
    let kib = |name| {
        status
            .lines()
            .find_map(|l| {
                l.strip_prefix(name)?
                    .split_whitespace()
                    .next()?
                    .parse::<u64>()
                    .ok()
            })
            .ok_or(io::ErrorKind::InvalidData)
    };
    // The container pays for page tables, but no limit of a process counts
    // them. Pages that are only read can cost a table each.
    let used = kib("VmHWM:")?.saturating_add(kib("VmPTE:")?);
    peak.fetch_max(used.saturating_mul(1024), Relaxed);
    Ok(())
}

async fn memory_limit(pid: i32, peak: &AtomicU64, process_bytes: u64) -> Failure {
    loop {
        sleep(Duration::from_millis(10)).await;
        if observe(pid, peak).is_ok() && peak.load(Relaxed) > process_bytes {
            return Failure::limited(FailureKind::ProgramLimit, engine::Limit::Memory.as_str());
        }
    }
}
fn kill_group(pid: i32) -> io::Result<()> {
    if unsafe { libc::kill(-pid, libc::SIGKILL) } == 0 {
        return Ok(());
    }
    let err = io::Error::last_os_error();
    if err.raw_os_error() == Some(libc::ESRCH) {
        Ok(())
    } else {
        Err(err)
    }
}

fn reap_group(pid: i32) -> io::Result<bool> {
    loop {
        let member = unsafe { libc::waitpid(-pid, std::ptr::null_mut(), libc::WNOHANG) };
        if member > 0 {
            continue;
        }
        if member == 0 {
            return Ok(false);
        }
        let err = io::Error::last_os_error();
        return match err.raw_os_error() {
            Some(libc::ECHILD) => Ok(true),
            Some(libc::EINTR) => continue,
            _ => Err(err),
        };
    }
}

async fn cleanup<T>(
    child: &mut Child,
    pid: i32,
    metrics: &Metrics,
    deadline: Instant,
    tx: &tokio::sync::mpsc::Sender<Result<T, tonic::Status>>,
) -> bool {
    let mut group_done = false;
    let mut leader = None;
    #[cfg(feature = "test-engine")]
    let confirm_after = Instant::now()
        + Duration::from_millis(
            std::env::var("COMPUTE_TEST_CLEANUP_MS")
                .ok()
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(0),
        );
    let mut failed = false;
    let mut notified = false;
    loop {
        let reaped = (|| -> io::Result<bool> {
            let mut leaders = LEADERS.lock().map_err(|_| io::ErrorKind::Other)?;
            if !group_done {
                kill_group(pid)?;
                if leader.is_none() {
                    leader = child.try_wait()?
                }
                group_done = leader.is_some() && reap_group(pid)?;
            }
            #[cfg(feature = "test-engine")]
            if Instant::now() < confirm_after {
                return Ok(false);
            }
            if group_done {
                confirm_exit(pid, &mut leaders)?
            }
            Ok(group_done)
        })();
        if matches!(reaped, Ok(true)) {
            if failed {
                metrics.recovered();
            }
            return !failed && leader.is_some_and(|s| s.success());
        }
        if (reaped.is_err() || Instant::now() >= deadline) && !failed {
            metrics.quarantine();
            failed = true;
        }
        if failed && !notified {
            let _ = tx.try_send(Err(tonic::Status::unavailable("cleanup pending")));
            notified = true;
        }
        sleep(Duration::from_millis(if failed { 100 } else { 1 })).await;
    }
}

/// Never wrap this future in a cancellation timeout. The caller keeps
/// its permit until cleanup confirms that the group is gone.
pub async fn execute<T>(
    input: &Input,
    profile: &'static engine::Profile,
    tx: &tokio::sync::mpsc::Sender<Result<T, tonic::Status>>,
    metrics: &Metrics,
    deadline: Instant,
    run_until: Instant,
) -> Result<Done, Failure> {
    let (mut child, pid) = start(profile).map_err(|_| unavailable("spawn"))?;
    let peak = AtomicU64::new(0);
    let result = tokio::select! {
        biased;
        _=tx.closed()=>Err(unavailable("cancelled")),
        _=sleep_until(run_until)=>Err(expired()),
        fail=memory_limit(pid,&peak,profile.process_bytes)=>Err(fail),
        r=exchange(&mut child,pid,input,&peak)=>r.map_err(|_|unavailable("child")),
    };
    let clean = cleanup(&mut child, pid, metrics, deadline, tx).await;
    if Instant::now() >= deadline {
        return Err(expired());
    }
    let mut done = match result {
        Ok(done) if clean => done,
        Ok(_) => crate::failed(unavailable("child")),
        Err(failure) => crate::failed(failure),
    };
    done.peak_memory_bytes = peak.load(Relaxed);
    if done.peak_memory_bytes > profile.process_bytes {
        done.outcome = Some(munarium_compute_wire::v1::done::Outcome::Failure(
            Failure::limited(FailureKind::ProgramLimit, engine::Limit::Memory.as_str()),
        ))
    }
    Ok(done)
}
