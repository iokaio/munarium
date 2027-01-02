// SPDX-License-Identifier: Apache-2.0
//! The record store: the answer to "what did this hit actually say".
//!
//! Holds the stable source path, source id, node id, ordinal, text hash and
//! text for every chunk, so a historical exact-version read is answerable from
//! the artifact alone — **without consulting mutable source metadata** (§5.2).
//! That is the point: an artifact pinned by a session must still resolve its
//! citations after the source has been re-ingested, renamed, or deleted.
//!
//! Format `munarium-records@1`: a length-prefixed JSON-Lines body plus a
//! fixed-width offset index. Chosen for v1 because it is trivially verifiable
//! and debuggable by eye; the manifest names the format, so replacing it later
//! is a new physical artifact of the same logical version rather than a
//! migration.

use std::collections::{HashMap, HashSet};
use std::hash::BuildHasher;

use serde::{Deserialize, Serialize};

use crate::documents::RowSet;
use crate::store::ComponentBytes;
use crate::Error;

/// One stored chunk, as it will be returned with a hit.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChunkRecord {
    pub chunk_id: String,
    pub source_id: String,
    pub source_path: String,
    pub node_id: Option<String>,
    pub ordinal: u32,
    pub text: String,
    /// Lowercase hex of the chunk text's SHA-256, so a hit can be shown to be
    /// the bytes that were indexed rather than a later edit of them.
    pub text_sha256: String,
    /// Optional on pre-1.2 artifacts; preserved independently of mutable catalogs.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub metadata: std::collections::BTreeMap<String, String>,
}

/// The serialized pair: `chunks.bin` (bodies) and `chunks.idx` (offsets).
pub struct RecordsBlob {
    pub body: Vec<u8>,
    pub index: Vec<u8>,
}

/// Serialize records in the given order. Order is preserved exactly: the
/// ordinal is data, not a position, but the offset index addresses by position
/// and callers rely on stable iteration.
pub fn write_records(records: &[ChunkRecord]) -> Result<RecordsBlob, Error> {
    let mut body = Vec::new();
    let mut index = Vec::with_capacity(records.len() * 8);
    for r in records {
        let offset = body.len() as u64;
        index.extend_from_slice(&offset.to_le_bytes());
        let line = serde_json::to_vec(r).map_err(|e| Error::Invalid(e.to_string()))?;
        if line.contains(&b'\n') {
            // serde_json never emits a bare newline inside a compact document,
            // so this is a corrupt-encoder check rather than an input check --
            // but a newline here would silently shift every later offset.
            return Err(Error::Invalid(format!(
                "record {} serialized with an embedded newline",
                r.chunk_id
            )));
        }
        body.extend_from_slice(&line);
        body.push(b'\n');
    }
    Ok(RecordsBlob { body, index })
}

/// Read every record back. Validates the index against the body rather than
/// trusting either: both arrive from an untrusted store.
pub fn read_records(body: &[u8], index: &[u8]) -> Result<Vec<ChunkRecord>, Error> {
    (0..rows(index)?).map(|i| record(body, index, i)).collect()
}

fn rows(index: &[u8]) -> Result<usize, Error> {
    if !index.len().is_multiple_of(8) {
        return Err(Error::Integrity(format!(
            "record index is {} bytes, not a multiple of 8",
            index.len()
        )));
    }
    Ok(index.len() / 8)
}

fn record(body: &[u8], index: &[u8], i: usize) -> Result<ChunkRecord, Error> {
    let start = (i.checked_mul(8))
        .and_then(|at| crate::bytes::le_u64_at(index, at))
        .ok_or_else(|| Error::Integrity(format!("record {i} is not in the index")))?;
    let rest = usize::try_from(start)
        .ok()
        .and_then(|start| body.get(start..))
        .ok_or_else(|| {
            Error::Integrity(format!(
                "record {i} starts at {start}, past the {}-byte body",
                body.len()
            ))
        })?;
    let end = rest
        .iter()
        .position(|b| *b == b'\n')
        .ok_or_else(|| Error::Integrity(format!("record {i} has no terminator")))?;
    serde_json::from_slice(&rest[..end])
        .map_err(|e| Error::Integrity(format!("record {i} does not parse: {e}")))
}

/// The records of an open artifact. They are read when they are needed. In
/// memory remain what finds a record and the document of each one.
#[derive(Debug, Default)]
pub(crate) struct Records {
    body: ComponentBytes,
    index: ComponentBytes,
    hasher: std::hash::RandomState,
    /// The hash of each chunk id and its row, in ascending order.
    by_id: Vec<(u64, u32)>,
    sources: Vec<String>,
    /// The position in `sources`, for each row.
    source_of: Vec<u32>,
}

impl Records {
    /// Read and check every record once. `visit` sees each with its row.
    pub(crate) fn open(
        body: ComponentBytes,
        index: ComponentBytes,
        mut visit: impl FnMut(usize, &ChunkRecord),
    ) -> Result<Self, Error> {
        let count = rows(&index)?;
        if u32::try_from(count).is_err() {
            return Err(Error::Limit(
                "an artifact holds at most 2^32 passages".into(),
            ));
        }
        let mut out = Self {
            by_id: Vec::with_capacity(count),
            source_of: Vec::with_capacity(count),
            ..Self::default()
        };
        let mut positions: HashMap<String, u32> = HashMap::new();
        for row in 0..count {
            let record = record(&body, &index, row)?;
            visit(row, &record);
            let id = out.hasher.hash_one(record.chunk_id.as_str());
            out.by_id.push((id, row as u32));
            let next = positions.len() as u32;
            out.source_of
                .push(*positions.entry(record.source_id).or_insert(next));
        }
        out.by_id.sort_unstable();
        let mut sources: Vec<_> = positions.into_iter().collect();
        sources.sort_unstable_by_key(|(_, position)| *position);
        out.sources = sources.into_iter().map(|(source, _)| source).collect();
        // From now on a search reads single records, far apart.
        body.expect_random_reads();
        (out.body, out.index) = (body, index);
        Ok(out)
    }

    pub(crate) fn len(&self) -> usize {
        self.source_of.len()
    }

    pub(crate) fn get(&self, row: usize) -> Result<ChunkRecord, Error> {
        record(&self.body, &self.index, row)
    }

    pub(crate) fn find(&self, chunk_id: &str) -> Result<Option<(usize, ChunkRecord)>, Error> {
        let id = self.hasher.hash_one(chunk_id);
        let first = self.by_id.partition_point(|(other, _)| *other < id);
        for &(_, row) in self.by_id[first..].iter().take_while(|(h, _)| *h == id) {
            let record = self.get(row as usize)?;
            if record.chunk_id == chunk_id {
                return Ok(Some((row as usize, record)));
            }
        }
        Ok(None)
    }

    pub(crate) fn source(&self, row: usize) -> Option<&str> {
        let position = *self.source_of.get(row)?;
        self.sources.get(position as usize).map(String::as_str)
    }

    /// The rows of the documents with these ids.
    pub(crate) fn rows_of(&self, source_ids: &HashSet<String>) -> RowSet {
        let wanted: Vec<bool> = self
            .sources
            .iter()
            .map(|s| source_ids.contains(s))
            .collect();
        let mut rows = RowSet::new(self.len());
        for (row, &position) in self.source_of.iter().enumerate() {
            if wanted[position as usize] {
                rows.insert(row);
            }
        }
        rows
    }

    /// The documents that have one of `rows`, or any row at all.
    #[cfg(feature = "lexical-tantivy")]
    pub(crate) fn sources_in(&self, rows: Option<&RowSet>) -> Vec<&str> {
        let Some(rows) = rows else {
            return self.sources.iter().map(String::as_str).collect();
        };
        let mut found = vec![false; self.sources.len()];
        for row in rows.iter() {
            found[self.source_of[row] as usize] = true;
        }
        let sources = self.sources.iter().zip(found);
        sources
            .filter_map(|(s, found)| found.then_some(s.as_str()))
            .collect()
    }

    pub(crate) fn resident_bytes(&self) -> u64 {
        let text: usize = self.sources.iter().map(|s| s.len() + 24).sum();
        let held = self.body.resident_bytes() + self.index.resident_bytes();
        (held + text + self.len() * 20) as u64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(id: &str) -> ChunkRecord {
        ChunkRecord {
            chunk_id: id.into(),
            source_id: "src-1".into(),
            source_path: "a/b.md".into(),
            node_id: None,
            ordinal: 0,
            text: format!("body of {id}"),
            text_sha256: "0".repeat(64),
            metadata: Default::default(),
        }
    }

    #[test]
    fn records_round_trip_in_order() {
        let records = vec![rec("c1"), rec("c2"), rec("c3")];
        let blob = write_records(&records).unwrap();
        let back = read_records(&blob.body, &blob.index).unwrap();
        assert_eq!(back, records);
    }

    #[test]
    fn an_empty_set_round_trips() {
        let blob = write_records(&[]).unwrap();
        assert!(read_records(&blob.body, &blob.index).unwrap().is_empty());
    }

    #[test]
    fn a_truncated_index_is_refused_rather_than_guessed() {
        let blob = write_records(&[rec("c1")]).unwrap();
        let err = read_records(&blob.body, &blob.index[..7]).unwrap_err();
        assert!(err.to_string().contains("multiple of 8"), "{err}");
    }

    #[test]
    fn an_offset_past_the_body_is_refused() {
        let blob = write_records(&[rec("c1")]).unwrap();
        let bad = 9_999u64.to_le_bytes().to_vec();
        let err = read_records(&blob.body, &bad).unwrap_err();
        assert!(err.to_string().contains("past the"), "{err}");
    }

    /// Corruption inside a body must surface as an error, not as a record with
    /// plausible-looking wrong content.
    #[test]
    fn a_corrupt_body_is_refused() {
        let blob = write_records(&[rec("c1")]).unwrap();
        let mut body = blob.body.clone();
        body[3] = b'!';
        assert!(read_records(&body, &blob.index).is_err());
    }

    /// Unicode text must survive byte-for-byte: a citation quotes what was
    /// indexed, and a normalizing round trip would make the quote a paraphrase.
    #[test]
    fn unicode_text_survives_the_round_trip() {
        let mut r = rec("c1");
        r.text = "Café 東京 — “quoted”…".to_string();
        let blob = write_records(std::slice::from_ref(&r)).unwrap();
        let back = read_records(&blob.body, &blob.index).unwrap();
        assert_eq!(back[0].text, r.text);
    }
}
