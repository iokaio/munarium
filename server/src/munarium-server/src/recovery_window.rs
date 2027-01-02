// SPDX-License-Identifier: Apache-2.0
//! How far back a restore of the database must still find every object that
//! its rows name. See `docs/ops/backup-restore.md#recovery-window`.
use crate::settings::{self, RECOVERY_WINDOW_DAYS as SETTING};

const DAY: f64 = 24.0 * 3600.0;

/// The window in seconds, for `make_interval(secs => $n)`. With `None`,
/// nothing may be removed from object storage because no row names it. The
/// window begins at a database time that was read after the commit of the last
/// change that stopped naming the object. An erasure does not wait for it.
pub(crate) fn seconds() -> Result<Option<f64>, String> {
    parse(&SETTING.text())
}

fn parse(days: &str) -> Result<Option<f64>, String> {
    if days == settings::UNSET {
        return Ok(None);
    }
    // PostgreSQL can subtract this many days from the present time.
    let days = days.parse::<u16>().ok().filter(|days| *days > 0);
    let days = days.ok_or_else(|| {
        format!(
            "{} must be a whole number of days from 1 to {}. Leave it unset to keep \
             the objects that no row names any more",
            SETTING.name,
            u16::MAX
        )
    })?;
    Ok(Some(f64::from(days) * DAY))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_positive_number_of_days_permits_removal() {
        assert_eq!(parse(settings::UNSET), Ok(None));
        assert_eq!(parse("1"), Ok(Some(86_400.0)));
        assert_eq!(parse("35"), Ok(Some(3_024_000.0)));
        for wrong in ["0", "-1", "1.5", "", " 7", "forever", "65536"] {
            let refused = parse(wrong).unwrap_err();
            assert!(refused.contains("MUNARIUM_RECOVERY_WINDOW_DAYS"), "{wrong}");
        }
    }

    #[test]
    fn a_wrong_window_stops_the_start() {
        let _lock = crate::config::env_test_lock();
        let before = std::env::var(SETTING.name);
        std::env::set_var(SETTING.name, "0");
        let refused = crate::config::Config::from_env();
        match before {
            Ok(value) => std::env::set_var(SETTING.name, value),
            Err(_) => std::env::remove_var(SETTING.name),
        }
        assert!(refused.unwrap_err().contains(SETTING.name));
    }

    #[test]
    fn passages_only_in_parts_need_a_window() {
        let _lock = crate::config::env_test_lock();
        let names = ["MUNARIUM_INDEX_PASSAGES_IN_PARTS_FROM", SETTING.name];
        let before = names.map(|name| std::env::var(name).ok());
        let set = |name: &str, value: Option<&str>| match value {
            Some(value) => std::env::set_var(name, value),
            None => std::env::remove_var(name),
        };
        let read = |values: [Option<&str>; 2]| {
            names
                .iter()
                .zip(values)
                .for_each(|(name, value)| set(name, value));
            crate::datastore_builds::passages_in_parts_from()
        };
        let (off, refused, set_both) = (
            read([None, None]),
            read([Some("5"), None]),
            read([Some("5"), Some("35")]),
        );
        for (name, value) in names.iter().zip(&before) {
            set(name, value.as_deref());
        }
        assert_eq!(off.unwrap(), None);
        assert!(refused.unwrap_err().to_string().contains(SETTING.name));
        assert_eq!(set_both.unwrap(), Some(5));
    }
}
