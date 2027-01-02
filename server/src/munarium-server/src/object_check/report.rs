// SPDX-License-Identifier: Apache-2.0
//! The report directory. `state.json` holds the position and the counts and
//! names the length of `objects.jsonl` that belongs to them. A check that was
//! interrupted cuts the list back to that length and goes on from there, so
//! nothing is counted or listed twice.
use munarium_store_pg::object_check::{Kind, RowKey};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use uuid::Uuid;

const STATE: &str = "state.json";
const LIST: &str = "objects.jsonl";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(super) enum Mode {
    Presence,
    Digest,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) enum Verdict {
    Present(u64),
    Missing,
    WrongSize {
        want: u64,
        found: u64,
    },
    WrongDigest {
        want: String,
        found: String,
    },
    /// Absent, and the row gives this reason for it.
    NotRequired(String),
    NeverArrived,
    /// There, although the row records that Server removed the bytes.
    NotErased(u64),
    NotCheckable(&'static str),
}

impl Verdict {
    pub(super) fn is_loss(&self) -> bool {
        matches!(
            self,
            Self::Missing | Self::WrongSize { .. } | Self::WrongDigest { .. }
        )
    }
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct Counts {
    pub present: u64,
    pub present_bytes: u64,
    pub missing: u64,
    pub wrong_size: u64,
    pub wrong_digest: u64,
    /// By reason.
    pub not_required: BTreeMap<String, u64>,
    /// Registered for an upload that never finished.
    pub never_arrived: u64,
    /// Erased by right, and there again.
    pub not_erased: u64,
    /// By reason.
    pub not_checkable: BTreeMap<String, u64>,
}

impl Counts {
    fn add(&mut self, verdict: &Verdict) {
        match verdict {
            Verdict::Present(bytes) => {
                self.present += 1;
                self.present_bytes += bytes;
            }
            Verdict::Missing => self.missing += 1,
            Verdict::WrongSize { .. } => self.wrong_size += 1,
            Verdict::WrongDigest { .. } => self.wrong_digest += 1,
            Verdict::NotRequired(why) => *self.not_required.entry(why.clone()).or_default() += 1,
            Verdict::NeverArrived => self.never_arrived += 1,
            Verdict::NotErased(_) => self.not_erased += 1,
            Verdict::NotCheckable(why) => {
                *self.not_checkable.entry((*why).into()).or_default() += 1
            }
        }
    }

    pub(super) fn losses(&self) -> u64 {
        self.missing + self.wrong_size + self.wrong_digest
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct Position {
    pub kind: Kind,
    #[serde(flatten)]
    pub row: RowKey,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct State {
    pub format: u32,
    pub installation: Uuid,
    pub mode: Mode,
    /// Where the objects were looked for, without a credential.
    pub originals: String,
    pub search_artifacts: Option<String>,
    pub started_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
    pub finished: bool,
    /// The last row that is counted.
    pub position: Option<Position>,
    pub listed_bytes: u64,
    pub counts: BTreeMap<Kind, Counts>,
}

impl State {
    pub(super) fn losses(&self) -> u64 {
        self.counts.values().map(Counts::losses).sum()
    }

    pub(super) fn not_checkable(&self) -> u64 {
        let counts = self.counts.values();
        counts.flat_map(|c| c.not_checkable.values()).sum()
    }

    pub(super) fn not_erased(&self) -> u64 {
        self.counts.values().map(|c| c.not_erased).sum()
    }

    /// Anything that makes the counts of two runs differ.
    fn same_check(&self, other: &Self) -> bool {
        self.format == other.format
            && self.installation == other.installation
            && self.mode == other.mode
            && self.originals == other.originals
            && self.search_artifacts == other.search_artifacts
    }
}

/// One line of the list. IDs only: a file name can be content.
#[derive(Debug, Serialize)]
pub(super) struct Line<'a> {
    kind: Kind,
    tenant: &'a str,
    /// The index version of a search artifact.
    id: &'a str,
    #[serde(skip_serializing_if = "str::is_empty")]
    artifact: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    component: Option<&'a str>,
    result: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    expected_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    found_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    expected_sha256: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    found_sha256: Option<&'a str>,
}

impl<'a> Line<'a> {
    /// `None` for an object that is there.
    pub(super) fn of(
        kind: Kind,
        key: &'a RowKey,
        component: Option<&'a str>,
        verdict: &'a Verdict,
    ) -> Option<Self> {
        let mut line = Self {
            kind,
            tenant: &key.tenant,
            id: &key.id,
            artifact: &key.part,
            component,
            result: "missing",
            reason: None,
            expected_bytes: None,
            found_bytes: None,
            expected_sha256: None,
            found_sha256: None,
        };
        match verdict {
            Verdict::Present(_) => return None,
            Verdict::Missing => {}
            Verdict::WrongSize { want, found } => {
                line.result = "wrong-size";
                (line.expected_bytes, line.found_bytes) = (Some(*want), Some(*found));
            }
            Verdict::WrongDigest { want, found } => {
                line.result = "wrong-digest";
                (line.expected_sha256, line.found_sha256) =
                    (Some(want.as_str()), Some(found.as_str()));
            }
            Verdict::NotRequired(why) => {
                line.result = "not-required";
                line.reason = Some(why);
            }
            Verdict::NeverArrived => line.result = "never-arrived",
            Verdict::NotErased(found) => {
                line.result = "not-erased";
                line.found_bytes = Some(*found);
            }
            Verdict::NotCheckable(why) => {
                line.result = "not-checkable";
                line.reason = Some(why);
            }
        }
        Some(line)
    }
}

/// What one page adds. Nothing of it counts before [`Report::commit`].
pub(super) struct Page {
    list: Vec<u8>,
    counts: Counts,
}

impl Page {
    pub(super) fn new() -> Self {
        Self {
            list: Vec::new(),
            counts: Counts::default(),
        }
    }

    pub(super) fn add(
        &mut self,
        kind: Kind,
        key: &RowKey,
        component: Option<&str>,
        verdict: &Verdict,
    ) -> Result<(), String> {
        self.counts.add(verdict);
        if let Some(line) = Line::of(kind, key, component, verdict) {
            serde_json::to_writer(&mut self.list, &line).map_err(|e| e.to_string())?;
            self.list.push(b'\n');
        }
        Ok(())
    }
}

pub(super) struct Report {
    dir: PathBuf,
    /// Locked as long as the check runs.
    list: File,
    pub state: State,
}

impl Report {
    /// Start a report in an empty or new directory, or go on with one.
    pub(super) fn open(dir: &Path, fresh: State) -> Result<Self, String> {
        let failed = |e: std::io::Error| format!("the report directory cannot be used: {e}");
        fs::create_dir_all(dir).map_err(failed)?;
        let list = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join(LIST))
            .map_err(failed)?;
        list.try_lock()
            .map_err(|_| "another check is using the report directory".to_string())?;
        let mut report = Self {
            dir: dir.to_path_buf(),
            list,
            state: fresh,
        };
        match fs::read(dir.join(STATE)) {
            Ok(bytes) => {
                let old: State = serde_json::from_slice(&bytes)
                    .map_err(|_| "state.json in the report directory cannot be read")?;
                if old.finished {
                    return Err("the report is finished; name a new directory".into());
                }
                if !old.same_check(&report.state) {
                    return Err(
                        "the report belongs to another installation, mode or store; \
                                name a new directory"
                            .into(),
                    );
                }
                report.state = old;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if report.list.metadata().map_err(failed)?.len() != 0 {
                    return Err("the report directory holds a list without its state.json".into());
                }
                report.save()?;
            }
            Err(e) => return Err(failed(e)),
        }
        let listed = report.list.metadata().map_err(failed)?.len();
        if listed < report.state.listed_bytes {
            return Err(
                "objects.jsonl is shorter than state.json says; name a new directory".into(),
            );
        }
        report
            .list
            .set_len(report.state.listed_bytes)
            .and_then(|()| report.list.seek(SeekFrom::End(0)))
            .map_err(failed)?;
        Ok(report)
    }

    /// The list first and then the state that names its length.
    pub(super) fn commit(&mut self, page: Page, at: Position) -> Result<(), String> {
        self.list
            .write_all(&page.list)
            .and_then(|()| self.list.sync_data())
            .map_err(|e| format!("the list cannot be written: {e}"))?;
        let state = &mut self.state;
        state.listed_bytes += page.list.len() as u64;
        merge(state.counts.entry(at.kind).or_default(), page.counts);
        state.position = Some(at);
        self.save()
    }

    pub(super) fn finish(&mut self) -> Result<(), String> {
        self.state.finished = true;
        self.save()
    }

    fn save(&mut self) -> Result<(), String> {
        self.state.updated_at = chrono::Utc::now();
        let bytes = serde_json::to_vec_pretty(&self.state).map_err(|e| e.to_string())?;
        let next = self.dir.join("state.json.next");
        File::create(&next)
            .and_then(|mut f| f.write_all(&bytes).and_then(|()| f.sync_all()))
            .and_then(|()| fs::rename(&next, self.dir.join(STATE)))
            .map_err(|e| format!("state.json cannot be written: {e}"))
    }
}

fn merge(into: &mut Counts, page: Counts) {
    into.present += page.present;
    into.present_bytes += page.present_bytes;
    into.missing += page.missing;
    into.wrong_size += page.wrong_size;
    into.wrong_digest += page.wrong_digest;
    into.never_arrived += page.never_arrived;
    into.not_erased += page.not_erased;
    for (why, n) in page.not_required {
        *into.not_required.entry(why).or_default() += n;
    }
    for (why, n) in page.not_checkable {
        *into.not_checkable.entry(why).or_default() += n;
    }
}
