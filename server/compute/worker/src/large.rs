// SPDX-License-Identifier: Apache-2.0
//! The operator's choice of the large setting. It is off without the variable.
use std::{ffi::OsStr, io};

/// One large process, its table in this one, and a margin for the worker.
const CONTAINER_BYTES: u64 = 1536 << 20;
/// The memory limit of the container in version 2 and in version 1.
const LIMITS: [&str; 2] = [
    "/sys/fs/cgroup/memory.max",
    "/sys/fs/cgroup/memory/memory.limit_in_bytes",
];

/// A wrong value or too little memory stops the start. The kernel would
/// otherwise end the whole worker during the first large run.
pub fn setting(value: Option<&OsStr>) -> io::Result<bool> {
    let refuse = |text: &str| {
        tracing::error!("{text}");
        Err(io::ErrorKind::InvalidInput.into())
    };
    match value.map(OsStr::to_str) {
        None | Some(Some("disabled")) => return Ok(false),
        Some(Some("enabled")) => {}
        _ => return refuse("COMPUTE_LARGE must be enabled or disabled"),
    }
    let limit = LIMITS
        .iter()
        .find_map(|path| std::fs::read_to_string(path).ok());
    match limit {
        // Outside a container there is no such file.
        None => tracing::warn!(
            "COMPUTE_LARGE=enabled needs 1536 MiB of memory, and the limit of this worker is unknown"
        ),
        Some(text) if !enough(&text) => {
            return refuse(
                "COMPUTE_LARGE=enabled needs a container with at least 1536 MiB of memory",
            )
        }
        Some(_) => {}
    }
    Ok(true)
}

/// Version 2 writes `max` where there is no limit. Refuse any other text.
fn enough(limit: &str) -> bool {
    let limit = limit.trim();
    limit == "max"
        || limit
            .parse::<u64>()
            .is_ok_and(|bytes| bytes >= CONTAINER_BYTES)
}

#[test]
fn off_unless_chosen_and_never_in_a_small_container() {
    let set = |v: &str| setting(Some(OsStr::new(v))).ok();
    assert!(!setting(None).unwrap());
    assert_eq!(set("disabled"), Some(false));
    for wrong in ["", "true", "1", "Enabled", "enabled "] {
        assert_eq!(set(wrong), None, "{wrong:?}");
    }
    assert!(enough("max\n") && enough("1610612736\n"));
    for small in ["1610612735\n", "1073741824\n", "", "-1", "1.5g"] {
        assert!(!enough(small), "{small:?}");
    }
}
