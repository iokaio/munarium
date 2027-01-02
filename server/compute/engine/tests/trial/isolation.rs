// SPDX-License-Identifier: Apache-2.0
use std::io;
use std::os::unix::process::ExitStatusExt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn denied(code: i32) {
    assert_eq!(code, -1);
    assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::EPERM));
}

pub fn check(profile: &engine::Profile) {
    assert!(std::env::vars_os().next().is_none());
    // No actual worker credentials are present. EPERM, even for a nonexistent
    // path, distinguishes filtering from filesystem permissions or ENOENT.
    for path in [
        "/etc/compute/test-only.key",
        "/proc/self/status",
        "/proc/1/fd/0",
        "/etc/passwd",
        "/tmp/other-run",
    ] {
        let error = std::fs::File::open(path).unwrap_err();
        assert_eq!(error.raw_os_error(), Some(libc::EPERM));
    }
    assert_eq!(
        std::thread::Builder::new()
            .spawn(|| ())
            .unwrap_err()
            .raw_os_error(),
        Some(libc::EPERM)
    );
    // SAFETY: no borrowed resources or buffers cross these calls. If process
    // creation unexpectedly succeeds, the copy exits without touching Rust state.
    unsafe {
        denied(libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0));
        denied(libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0));
        let pid = libc::fork();
        if pid == 0 {
            libc::_exit(1)
        }
        denied(pid);
        let executable = libc::mmap(
            std::ptr::null_mut(),
            4096,
            libc::PROT_READ | libc::PROT_EXEC,
            libc::MAP_ANONYMOUS | libc::MAP_PRIVATE,
            -1,
            0,
        );
        assert_eq!(executable, libc::MAP_FAILED);
        assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::EPERM));
        // RLIMIT_DATA does not count these, so the call list refuses them.
        for flags in [
            libc::MAP_SHARED,
            libc::MAP_SHARED_VALIDATE,
            libc::MAP_PRIVATE | libc::MAP_GROWSDOWN,
        ] {
            let uncounted = libc::mmap(
                std::ptr::null_mut(),
                profile.process_bytes as usize,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_ANONYMOUS | flags,
                -1,
                0,
            );
            assert_eq!(uncounted, libc::MAP_FAILED, "flags {flags:#x}");
            assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::EPERM));
        }
        let allocation = libc::mmap(
            std::ptr::null_mut(),
            profile.process_bytes as usize,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_ANONYMOUS | libc::MAP_PRIVATE,
            -1,
            0,
        );
        assert_eq!(allocation, libc::MAP_FAILED);
        assert_eq!(
            io::Error::last_os_error().raw_os_error(),
            Some(libc::ENOMEM)
        );
        // Neither RLIMIT_DATA nor the resident size counts addresses that are
        // only read, but each 2 MiB of them costs a page table of 4 KiB.
        const PART: usize = 64 << 20;
        let most = profile.address_bytes as usize / PART;
        let mut parts = Vec::with_capacity(most);
        while parts.len() < most {
            let part = libc::mmap(
                std::ptr::null_mut(),
                PART,
                libc::PROT_READ,
                libc::MAP_ANONYMOUS | libc::MAP_PRIVATE | libc::MAP_NORESERVE,
                -1,
                0,
            );
            if part == libc::MAP_FAILED {
                break;
            }
            for page in (0..PART).step_by(2 << 20) {
                part.cast::<u8>().add(page).read_volatile();
            }
            parts.push(part);
        }
        let error = io::Error::last_os_error().raw_os_error();
        assert!(parts.len() < most, "no limit for page tables");
        assert_eq!(error, Some(libc::ENOMEM));
        for part in parts {
            assert_eq!(libc::munmap(part, PART), 0);
        }
    }
}

/// Fail in native code after preparation, in the way that the name says.
pub fn fail(kind: &str) {
    assert!(engine::prepare_process(&engine::STANDARD).is_ok());
    // SAFETY: none. Both end a process that holds nothing.
    unsafe {
        match kind {
            "read" => (std::hint::black_box(0usize) as *const u8).read_volatile(),
            _ => libc::abort(),
        }
    };
}

/// A native failure must end the child by a signal at once, not at the
/// deadline. Its parent then reports compute-unavailable.
pub fn check_failures() {
    for kind in ["read", "abort"] {
        let start = Instant::now();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .env_clear()
            .args(["fail", kind])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        while child.try_wait().unwrap().is_none() && start.elapsed() < Duration::from_secs(3) {
            std::thread::sleep(Duration::from_millis(10));
        }
        let elapsed = start.elapsed();
        let _ = child.kill();
        let status = child.wait().unwrap();
        println!("native {kind}: {status} ms={}", elapsed.as_millis());
        assert!(elapsed < Duration::from_secs(3), "{kind} went on");
        assert!(status.signal().is_some(), "{kind}: {status}");
    }
}

/// The child inherits all of the parent's filters, then adds exactly one
/// across its main, clock and execution threads before receiving any input.
pub fn check_threads(pid: u32) {
    fn field(status: &str, key: &str) -> u32 {
        status
            .lines()
            .find_map(|s| s.strip_prefix(key))
            .unwrap()
            .trim()
            .parse()
            .unwrap()
    }
    let parent = std::fs::read_to_string("/proc/self/status").unwrap();
    let expected = field(&parent, "Seccomp_filters:") + 1;
    let mut count = 0;
    for entry in std::fs::read_dir(format!("/proc/{pid}/task")).unwrap() {
        let status = std::fs::read_to_string(entry.unwrap().path().join("status")).unwrap();
        assert_eq!(field(&status, "Seccomp:"), 2);
        assert_eq!(field(&status, "Seccomp_filters:"), expected);
        assert_eq!(field(&status, "NoNewPrivs:"), 1);
        count += 1;
    }
    assert_eq!(count, 3);
}
