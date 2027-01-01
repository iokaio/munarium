// SPDX-License-Identifier: Apache-2.0
//! Deployment inputs for the v2 queue. Resolve automatic lengths only after
//! the MCP request pool and the deployment replica count are known.
use munarium_limits::Limit;

#[derive(Clone)]
pub(crate) struct QueueSettings {
    pub(super) name: String,
    pub(crate) waiting: i32,
    pub(crate) tenant: i32,
    pub(crate) token: i32,
    pub(crate) wait_ms: i32,
}

impl QueueSettings {
    pub(super) fn read(get: &impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        use crate::settings::*;
        let number = |key: &str, limit: Limit| {
            let value = match get(key) {
                Some(v) => v
                    .parse::<u64>()
                    .map_err(|_| format!("{key} requires a whole number"))?,
                None => limit.default_value(),
            };
            limit.check(value).map_err(|e| format!("{key}: {e}"))?;
            i32::try_from(value).map_err(|_| format!("{key} exceeds the database integer range"))
        };
        let name = get(COMPUTE_QUEUE.name).unwrap_or_else(|| COMPUTE_QUEUE.default.to_owned());
        if name.is_empty() || name.len() > 1024 || name.chars().any(char::is_control) {
            return Err(
                "MUNARIUM_COMPUTE_QUEUE needs 1 to 1024 UTF-8 bytes without control characters"
                    .into(),
            );
        }
        Ok(Self {
            name,
            waiting: number(COMPUTE_QUEUE_LENGTH.name, Limit::CodeWaiting)?,
            tenant: number(COMPUTE_QUEUE_TENANT.name, Limit::CodeTenant)?,
            token: number(COMPUTE_TOKEN_RUNS.name, Limit::CodeToken)?,
            wait_ms: number(COMPUTE_WAIT_MS.name, Limit::CodeWaitMs)?,
        })
    }

    pub(crate) fn resolve(&mut self, replicas: u32, slots: usize) -> Result<(), String> {
        if self.waiting == 0 {
            let per_server = (slots / 4).max(1);
            self.waiting = per_server
                .checked_mul(replicas as usize)
                .and_then(|n| i32::try_from(n).ok())
                .filter(|&n| n > 0)
                .ok_or("Set MUNARIUM_COMPUTE_QUEUE_LENGTH explicitly for this replica count")?;
        }
        if self.tenant == 0 {
            self.tenant = (self.waiting / 4).max(1);
        }
        if self.tenant > self.waiting || self.token > self.tenant {
            return Err(format!(
                "Queue {} requires MUNARIUM_COMPUTE_TOKEN_RUNS <= MUNARIUM_COMPUTE_QUEUE_TENANT <= MUNARIUM_COMPUTE_QUEUE_LENGTH", self.name
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queue_lengths_follow_replica_and_request_budgets() {
        let mut defaults = QueueSettings::read(&|_| None).unwrap();
        defaults.resolve(16, 256).unwrap();
        assert_eq!(
            (
                defaults.waiting,
                defaults.tenant,
                defaults.token,
                defaults.wait_ms
            ),
            (1024, 256, 1, 30000)
        );
        let mut shared = QueueSettings::read(&|k| match k {
            "MUNARIUM_COMPUTE_QUEUE_LENGTH" | "MUNARIUM_COMPUTE_QUEUE_TENANT" => Some("60".into()),
            "MUNARIUM_COMPUTE_TOKEN_RUNS" => Some("8".into()),
            _ => None,
        })
        .unwrap();
        shared.resolve(1, 1).unwrap();
        assert_eq!((shared.waiting, shared.tenant, shared.token), (60, 60, 8));
        shared.token = 61;
        assert!(shared.resolve(1, 1).is_err());
        assert!(
            QueueSettings::read(&|k| (k == "MUNARIUM_COMPUTE_QUEUE").then(|| "x".repeat(1025)))
                .is_err()
        );
        for (name, bad) in [
            ("MUNARIUM_COMPUTE_QUEUE_LENGTH", "2147483648"),
            ("MUNARIUM_COMPUTE_QUEUE_TENANT", "2147483648"),
            ("MUNARIUM_COMPUTE_TOKEN_RUNS", "0"),
            ("MUNARIUM_COMPUTE_WAIT_MS", "0"),
        ] {
            assert!(QueueSettings::read(&|k| (k == name).then(|| bad.into())).is_err());
        }
    }
}
