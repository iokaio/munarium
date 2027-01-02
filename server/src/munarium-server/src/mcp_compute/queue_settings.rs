// SPDX-License-Identifier: Apache-2.0
//! Deployment inputs for the v2 queue. Resolve automatic lengths only after
//! the MCP request pool and the deployment replica count are known.
use munarium_limits::Limit;

#[derive(Clone)]
pub(crate) struct QueueSettings {
    pub(super) revision: i64,
    pub(crate) connections: u32,
    pub(crate) seals: u32,
    pub(super) inputs: [i32; 3],
    pub(super) per_server: i32,
    pub(crate) current:
        tokio::sync::watch::Sender<Option<munarium_store_pg::compute::registry::CurrentPolicy>>,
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
        let requested = get(COMPUTE_QUEUE.name);
        let name = requested.unwrap_or_else(|| "default".to_owned());
        if name.is_empty() || name.len() > 1024 || name.chars().any(char::is_control) {
            return Err(
                "MUNARIUM_COMPUTE_QUEUE needs 1 to 1024 UTF-8 bytes without control characters"
                    .into(),
            );
        }
        let revision = match get(COMPUTE_POLICY_REVISION.name) {
            None => 1,
            Some(value) => value
                .parse::<i64>()
                .ok()
                .filter(|v| *v > 0)
                .ok_or("MUNARIUM_COMPUTE_POLICY_REVISION requires a positive 64-bit integer")?,
        };
        Ok(Self {
            revision,
            seals: 2,
            inputs: [0; 3],
            per_server: 1,
            current: tokio::sync::watch::channel(None).0,
            connections: number(COMPUTE_CONNECTIONS.name, Limit::CodeConnections)? as u32,
            name,
            waiting: number(COMPUTE_QUEUE_LENGTH.name, Limit::CodeWaiting)?,
            tenant: number(COMPUTE_QUEUE_TENANT.name, Limit::CodeTenant)?,
            token: number(COMPUTE_TOKEN_RUNS.name, Limit::CodeToken)?,
            wait_ms: number(COMPUTE_WAIT_MS.name, Limit::CodeWaitMs)?,
        })
    }

    pub(super) fn reply_bytes(&self) -> usize {
        // Each ID carries one field tag and a length. The checked deployment
        // maximum leaves 32 bytes for the revision and envelope.
        (32 + 18 * self.connections as usize).max(4096)
    }

    pub(crate) fn resolve(&mut self, replicas: u32, slots: usize) -> Result<(), String> {
        self.inputs = [self.waiting, self.tenant, self.token];
        if self.waiting == 0 {
            let per_server = (slots / 4).max(1);
            self.per_server =
                i32::try_from(per_server).map_err(|_| "MCP request pool too large")?;
            self.waiting = per_server
                .checked_mul(replicas as usize)
                .and_then(|n| i32::try_from(n).ok())
                .filter(|&n| n > 0)
                .ok_or("Set MUNARIUM_COMPUTE_QUEUE_LENGTH explicitly for this replica count")?;
            self.waiting = self.waiting.max(self.tenant).max(self.token);
        }
        if self.tenant == 0 {
            self.tenant = (self.waiting / 4).max(1).max(self.token);
        }
        if self.token == 0 {
            self.token = (self.tenant / 4).max(1);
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
    fn explicit_queue_and_connection_budget() {
        let defaults = QueueSettings::read(&|_| None).unwrap();
        assert_eq!(defaults.name, "default");
        assert_eq!(defaults.reply_bytes(), 4096);
        let queue = QueueSettings::read(&|k| match k {
            "MUNARIUM_COMPUTE_QUEUE" => Some("default".into()),
            "MUNARIUM_COMPUTE_CONNECTIONS" => Some("300".into()),
            _ => None,
        })
        .unwrap();
        assert_eq!(queue.name, "default");
        assert_eq!(queue.reply_bytes(), 5432);
        for value in ["0", "238609293"] {
            assert!(QueueSettings::read(
                &|k| (k == "MUNARIUM_COMPUTE_CONNECTIONS").then(|| value.into())
            )
            .is_err());
        }
    }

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
            (1024, 256, 64, 30000)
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
            ("MUNARIUM_COMPUTE_TOKEN_RUNS", "2147483648"),
            ("MUNARIUM_COMPUTE_WAIT_MS", "0"),
        ] {
            assert!(QueueSettings::read(&|k| (k == name).then(|| bad.into())).is_err());
        }
    }
}
