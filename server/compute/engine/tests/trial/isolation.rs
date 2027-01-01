// SPDX-License-Identifier: Apache-2.0
use std::io;

fn denied(code: i32) {
    assert_eq!(code, -1);
    assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::EPERM));
}

pub fn check() {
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
        let allocation = libc::mmap(
            std::ptr::null_mut(),
            engine::PROCESS_BYTES as usize,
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
