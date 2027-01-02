// SPDX-License-Identifier: Apache-2.0
//! Irreversible restrictions for a single-use Linux child.
use super::{unavailable, Failure, Profile};
use libc::{c_long, sock_filter, sock_fprog};

#[cfg(target_arch = "x86_64")]
const ARCH: u32 = 0xc000003e;
#[cfg(target_arch = "aarch64")]
const ARCH: u32 = 0xc00000b7;
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
const ARCH: u32 = 0; // Refuse an unknown ABI.

fn checked(rc: c_long) -> Result<(), Failure> {
    if rc == 0 {
        Ok(())
    } else {
        Err(unavailable())
    }
}

pub fn restrict(profile: &Profile) -> Result<(), Failure> {
    if ARCH == 0 || std::env::vars_os().next().is_some() {
        return Err(unavailable());
    }
    // SAFETY: no pointers are retained. The caller is the single-threaded
    // child, before opening the guest or starting the deadline thread.
    unsafe {
        checked(libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) as c_long)?;
        checked(libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) as c_long)?;
        checked(libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0) as c_long)?;
        checked(libc::syscall(libc::SYS_close_range, 2u32, u32::MAX, 0u32))?;
    }
    for (resource, max) in [
        (libc::RLIMIT_CORE, 0),
        (libc::RLIMIT_FSIZE, 0),
        (libc::RLIMIT_CPU, profile.deadline_ms / 1000 + 2),
        (libc::RLIMIT_DATA, profile.process_bytes),
        // No other limit counts the kernel's memory for page tables and for
        // the record of each mapping. The supervisor counts page tables too.
        (libc::RLIMIT_AS, profile.address_bytes),
    ] {
        let mut bounds = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: bounds is writable and valid throughout both system calls.
        unsafe {
            checked(libc::getrlimit(resource, &mut bounds) as c_long)?;
            bounds.rlim_max = bounds.rlim_max.min(max);
            bounds.rlim_cur = bounds.rlim_cur.min(bounds.rlim_max);
            checked(libc::setrlimit(resource, &bounds) as c_long)?;
        }
    }
    Ok(())
}

// Classic BPF on Linux seccomp_data. Check the ABI before the syscall number.
// Both architectures use little-endian low words at the same offsets.
fn op(code: u16, k: u32, jt: u8, jf: u8) -> sock_filter {
    sock_filter { code, k, jt, jf }
}

pub fn install() -> Result<(), Failure> {
    const LOAD: u16 = 0x20; // LD W ABS
    const EQ: u16 = 0x15; // JMP JEQ K
    const SET: u16 = 0x45; // JMP JSET K
    const RET: u16 = 0x06;
    let allow = op(RET, libc::SECCOMP_RET_ALLOW, 0, 0);
    let deny = op(RET, libc::SECCOMP_RET_ERRNO | libc::EPERM as u32, 0, 0);
    let mut code = vec![
        op(LOAD, 4, 0, 0),
        op(EQ, ARCH, 1, 0),
        op(RET, libc::SECCOMP_RET_KILL_PROCESS, 0, 0),
        op(LOAD, 0, 0, 0),
    ];
    for (call, fd) in [(libc::SYS_read, 0), (libc::SYS_write, 1)] {
        code.extend([
            op(EQ, call as u32, 0, 4),
            op(LOAD, 16, 0, 0),
            op(EQ, fd, 0, 1),
            allow,
            deny,
        ]);
    }
    // RLIMIT_DATA counts neither shared mappings nor those that grow like a
    // stack. The engine needs none of them after preparation.
    let uncounted = libc::MAP_SHARED | libc::MAP_GROWSDOWN;
    code.extend([
        op(EQ, libc::SYS_mmap as u32, 0, 6),
        op(LOAD, 32, 0, 0),
        op(SET, libc::PROT_EXEC as u32, 3, 0),
        op(LOAD, 40, 0, 0),
        op(SET, uncounted as u32, 1, 0),
        allow,
        deny,
        op(EQ, libc::SYS_mprotect as u32, 0, 4),
        op(LOAD, 32, 0, 0),
        op(SET, libc::PROT_EXEC as u32, 1, 0),
        allow,
        deny,
    ]);
    // After a fault in native code the signal handlers call rt_sigaction to
    // restore the default action, and return to the fault. An error here would
    // repeat it until the deadline. Nothing else calls rt_sigaction now, so
    // end the process.
    code.extend([
        op(EQ, libc::SYS_rt_sigaction as u32, 0, 1),
        op(RET, libc::SECCOMP_RET_KILL_PROCESS, 0, 0),
    ]);
    for call in [
        libc::SYS_brk,
        libc::SYS_munmap,
        libc::SYS_mremap,
        libc::SYS_madvise,
        libc::SYS_futex,
        libc::SYS_sched_yield,
        libc::SYS_clock_gettime,
        libc::SYS_clock_nanosleep,
        libc::SYS_nanosleep,
        libc::SYS_rt_sigreturn,
        libc::SYS_rt_sigprocmask,
        libc::SYS_sigaltstack,
        libc::SYS_exit,
        libc::SYS_exit_group,
    ] {
        code.extend([op(EQ, call as u32, 0, 1), allow]);
    }
    code.push(deny);
    let filter = sock_fprog {
        len: code.len() as u16,
        filter: code.as_mut_ptr(),
    };
    // SAFETY: the kernel copies this program before returning. TSYNC covers
    // the clock thread too. A positive thread ID means synchronization failed.
    unsafe {
        checked(libc::syscall(
            libc::SYS_seccomp,
            libc::SECCOMP_SET_MODE_FILTER,
            libc::SECCOMP_FILTER_FLAG_TSYNC,
            &filter,
        ))
    }
}
