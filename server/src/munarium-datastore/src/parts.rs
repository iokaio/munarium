// SPDX-License-Identifier: Apache-2.0
//! A collection's search index in several artifacts.
//!
//! The newest artifact, the head, lists the other parts and the documents of
//! each that no longer count, because they were replaced or removed. Its
//! identity covers the list, so a binding to the head still names the whole
//! index, and an older head keeps its own list and its own answers.
//!
//! Every document's passages are searchable in exactly one part. Ranking uses
//! figures over all searchable passages, so an answer does not depend on how
//! the passages are divided.

use serde::{Deserialize, Serialize};

use crate::documents::DocumentTable;
use crate::model::{ArtifactManifest, BuildSpec};
use crate::shard::{BUILD_SPEC, DOCUMENTS, MANIFEST};
use crate::store::ArtifactStore;
use crate::verify::{validate_manifest, verify_component, Limits, ReaderCapabilities};
use crate::Error;

/// A reader without this feature refuses a head. It would otherwise answer
/// from a fraction of the documents.
pub const FEATURE_BIT: &str = "parts.v1";
pub const PART_LIST: &str = "parts/list.json";
const LIST_VERSION: u32 = 1;

/// One artifact beside the head.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartRef {
    /// The index version that the part was built for.
    pub index_version_id: String,
    pub artifact_id: String,
    /// Every passage in the part, excluded ones included.
    pub passages: u64,
    /// Documents of this part that no longer count, in ascending order.
    pub excluded: Vec<String>,
}

/// The other parts of an index, and how much the whole index holds.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct PartList {
    list_version: u32,
    /// Every passage that counts, in the head and in all parts. A reader that
    /// finds another number lacks a part.
    pub passages: u64,
    pub parts: Vec<PartRef>,
}

impl PartList {
    pub(crate) fn new(parts: Vec<PartRef>, passages: u64) -> Self {
        Self {
            list_version: LIST_VERSION,
            passages,
            parts,
        }
    }
}

pub(crate) fn to_bytes(list: &PartList) -> Result<Vec<u8>, Error> {
    check(&list.parts)?;
    crate::canonical::canonical_bytes(list)
}

pub(crate) fn from_bytes(bytes: &[u8]) -> Result<PartList, Error> {
    let list: PartList = serde_json::from_slice(bytes)
        .map_err(|e| Error::Invalid(format!("part list does not parse: {e}")))?;
    if list.list_version != LIST_VERSION {
        return Err(Error::Unsupported(format!(
            "part list version {}, this reader supports {LIST_VERSION}",
            list.list_version
        )));
    }
    check(&list.parts)?;
    Ok(list)
}

fn check(parts: &[PartRef]) -> Result<(), Error> {
    let mut seen = std::collections::HashSet::new();
    for part in parts {
        if !seen.insert(&part.artifact_id) {
            return Err(Error::Invalid(format!(
                "part {} is listed twice",
                part.artifact_id
            )));
        }
        if !part.excluded.is_sorted_by(|a, b| a < b) {
            return Err(Error::Invalid(format!(
                "the excluded documents of part {} are not in order",
                part.artifact_id
            )));
        }
    }
    Ok(())
}

/// What a build needs to know about an artifact that it may keep as a part:
/// everything but the passages and their indexes.
#[derive(Debug, Clone)]
pub struct Outline {
    pub spec: BuildSpec,
    pub passages: u64,
    pub parts: Vec<PartRef>,
    /// Each document with its number of passages. `None` if the artifact has
    /// no table of documents.
    pub documents: Option<Vec<(String, u64)>>,
}

impl Outline {
    /// Read and verify the small components of an artifact.
    pub fn read(
        store: &dyn ArtifactStore,
        artifact_id: &str,
        reader: &ReaderCapabilities,
        limits: &Limits,
    ) -> Result<Self, Error> {
        let bytes = store.get_component(MANIFEST, None)?;
        crate::verify::verify_manifest_bytes(&bytes, artifact_id)?;
        let manifest: ArtifactManifest = serde_json::from_slice(&bytes)
            .map_err(|e| Error::Invalid(format!("manifest does not parse: {e}")))?;
        validate_manifest(&manifest, reader, limits)?;
        let read = |path: &str| -> Result<Option<Vec<u8>>, Error> {
            let Some(component) = manifest.components.iter().find(|c| c.path == path) else {
                return Ok(None);
            };
            let bytes = store.get_component(path, None)?;
            verify_component(component, &bytes)?;
            Ok(Some(bytes))
        };
        let spec = read(BUILD_SPEC)?
            .ok_or_else(|| Error::Integrity("the artifact has no build specification".into()))?;
        let documents = match read(DOCUMENTS)?.map(|b| DocumentTable::from_bytes(&b)) {
            None | Some(Err(Error::Unsupported(_))) => None,
            Some(table) => Some(table?.passages()),
        };
        Ok(Self {
            spec: serde_json::from_slice(&spec)
                .map_err(|e| Error::Invalid(format!("build specification: {e}")))?,
            passages: manifest.counts.chunks,
            parts: read(PART_LIST)?.map_or(Ok(Vec::new()), |b| from_bytes(&b).map(|l| l.parts))?,
            documents,
        })
    }
}

#[cfg(feature = "lexical-tantivy")]
pub use open::{OpenParts, PartRows};

#[cfg(feature = "lexical-tantivy")]
mod open {
    use std::cmp::Ordering;
    use std::collections::{HashMap, HashSet};
    use std::sync::Arc;

    use crate::diagnostics::{CandidateBatch, CandidateDiagnostics};
    use crate::documents::{DocumentRestriction, RowSet};
    use crate::lexical::{LexicalPlan, Statistics};
    use crate::records::ChunkRecord;
    use crate::shard::OpenShard;
    use crate::vector::Candidate;
    use crate::Error;

    /// What the excluded documents of a part take away from it.
    #[derive(Debug)]
    struct Remaining {
        rows: Arc<RowSet>,
        excluded_tokens: u64,
        excluded_doc_freq: HashMap<String, u64>,
    }

    #[derive(Debug)]
    struct Part {
        shard: Arc<OpenShard>,
        /// `None` if every passage counts.
        remaining: Option<Remaining>,
    }

    impl Part {
        fn open(shard: Arc<OpenShard>, excluded: &[String]) -> Result<Self, Error> {
            if excluded.is_empty() {
                return Ok(Self {
                    shard,
                    remaining: None,
                });
            }
            let excluded = shard.rows_of(&excluded.iter().cloned().collect());
            let mut remaining = Remaining {
                rows: Arc::new(RowSet::new(0)),
                excluded_tokens: 0,
                excluded_doc_freq: HashMap::new(),
            };
            let mut rows = RowSet::new(shard.passages());
            // The engine's own figures include the excluded passages. The same
            // analyzer over the same text gives exactly their share.
            let mut analyze = shard.analyzer()?;
            for row in 0..shard.passages() {
                if !excluded.contains(row) {
                    rows.insert(row);
                    continue;
                }
                let tokens = analyze(&shard.table().get(row)?.text);
                remaining.excluded_tokens += tokens.len() as u64;
                for token in tokens.into_iter().collect::<HashSet<_>>() {
                    *remaining.excluded_doc_freq.entry(token).or_default() += 1;
                }
            }
            remaining.rows = Arc::new(rows);
            Ok(Self {
                shard,
                remaining: Some(remaining),
            })
        }

        fn rows(&self) -> Option<&Arc<RowSet>> {
            self.remaining.as_ref().map(|r| &r.rows)
        }

        fn restrict(&self, selected: RowSet) -> Arc<RowSet> {
            Arc::new(match self.rows() {
                Some(rows) => selected.intersection(rows),
                None => selected,
            })
        }
    }

    /// Selected rows of every part, in the order of the parts.
    #[derive(Debug, Clone)]
    pub struct PartRows(Vec<Arc<RowSet>>);

    impl PartRows {
        pub fn len(&self) -> usize {
            self.0.iter().map(|rows| rows.len()).sum()
        }

        pub fn is_empty(&self) -> bool {
            self.0.iter().all(|rows| rows.is_empty())
        }
    }

    /// A whole index: the head and the parts that it lists, or one artifact.
    #[derive(Debug)]
    pub struct OpenParts {
        parts: Vec<Part>,
        passages: u64,
        tokens: u64,
        resident_bytes: u64,
    }

    impl OpenParts {
        /// `others` are the opened parts of [`OpenShard::parts`], in its order.
        /// They are empty for an artifact that lists none. A small part may
        /// have another vector engine than a large one: every engine gives
        /// the exact cosine distance of each candidate that it finds.
        pub fn open(head: Arc<OpenShard>, others: Vec<Arc<OpenShard>>) -> Result<Self, Error> {
            let listed = head.parts().to_vec();
            if listed.len() != others.len() {
                return Err(Error::Invalid(format!(
                    "the head lists {} parts, {} were opened",
                    listed.len(),
                    others.len()
                )));
            }
            let shape = (head.manifest.counts.dimensions, head.has_lexical());
            let mut parts = vec![Part::open(Arc::clone(&head), &[])?];
            for (named, shard) in listed.iter().zip(others) {
                if named.artifact_id != shard.artifact_id
                    || named.passages != shard.passages() as u64
                {
                    return Err(Error::Invalid(format!(
                        "part {} was listed, {} was opened",
                        named.artifact_id, shard.artifact_id
                    )));
                }
                if (shard.manifest.counts.dimensions, shard.has_lexical()) != shape {
                    return Err(Error::Invalid(format!(
                        "part {} has vectors of another size than the head, or no index of words",
                        named.artifact_id
                    )));
                }
                if shard.reading().is_none() || shard.reading() != head.reading() {
                    return Err(Error::Invalid(format!(
                        "part {} was analyzed or embedded otherwise than the head",
                        named.artifact_id
                    )));
                }
                parts.push(Part::open(shard, &named.excluded)?);
            }
            if parts.len() > 1 {
                only_once(&parts)?;
            }
            let (mut passages, mut tokens) = (0, 0);
            for part in &parts {
                let excluded = part.remaining.as_ref();
                passages += excluded.map_or(part.shard.passages(), |r| r.rows.len()) as u64;
                if shape.1 {
                    let excluded = excluded.map_or(0, |r| r.excluded_tokens);
                    tokens += less(part.shard.lexical_tokens()?, excluded)?;
                }
            }
            // A part can itself be an older head. Its own list does not count,
            // so the number tells whether this list names everything.
            if let Some(expected) = head.index_passages().filter(|n| *n != passages) {
                return Err(Error::Integrity(format!(
                    "the index has {expected} passages, its parts have {passages}"
                )));
            }
            let remaining = parts.iter().filter_map(|part| part.remaining.as_ref());
            let held = remaining.map(|r| {
                let words: usize = r.excluded_doc_freq.keys().map(|w| w.len() + 40).sum();
                words + r.rows.resident_bytes()
            });
            let resident_bytes = held.sum::<usize>() as u64;
            Ok(Self {
                parts,
                passages,
                tokens,
                resident_bytes,
            })
        }

        /// The only artifact of an index in one part.
        fn only(&self) -> Option<&OpenShard> {
            match self.parts.as_slice() {
                [part] if part.remaining.is_none() => Some(&part.shard),
                _ => None,
            }
        }

        fn head(&self) -> &OpenShard {
            &self.parts[0].shard
        }

        /// As [`OpenShard::select`], for every part. `None` if a part has no
        /// table of documents.
        pub fn select(&self, restriction: &DocumentRestriction) -> Option<PartRows> {
            let rows = self.parts.iter().map(|part| {
                let selected = part.shard.select(restriction)?;
                Some(part.restrict(selected))
            });
            Some(PartRows(rows.collect::<Option<_>>()?))
        }

        /// The searchable rows of the documents with these ids.
        pub fn rows_of(&self, source_ids: &HashSet<String>) -> PartRows {
            let rows = self.parts.iter();
            PartRows(
                rows.map(|part| part.restrict(part.shard.rows_of(source_ids)))
                    .collect(),
            )
        }

        pub fn analyze(&self, text: &str) -> Result<Vec<String>, Error> {
            self.head().analyze(text)
        }

        /// The searchable passage with this id.
        pub fn record(&self, chunk_id: &str) -> Result<Option<ChunkRecord>, Error> {
            for part in &self.parts {
                if let Some((row, record)) = part.shard.row(chunk_id)? {
                    if part.rows().is_none_or(|rows| rows.contains(row)) {
                        return Ok(Some(record));
                    }
                }
            }
            Ok(None)
        }

        /// The memory that the excluded documents of the parts need, beside
        /// [`OpenShard::resident_bytes`] of each part.
        pub fn resident_bytes(&self) -> u64 {
            self.resident_bytes
        }

        /// As [`OpenShard::lexical_candidates_in`]. A passage gets the score it
        /// would have if all searchable passages were in one artifact.
        pub fn lexical_candidates_in(
            &self,
            plan: &LexicalPlan,
            limit: usize,
            allowed: Option<&PartRows>,
            stop: &dyn Fn() -> bool,
        ) -> Result<CandidateBatch, Error> {
            if let Some(shard) = self.only() {
                return shard.lexical_candidates_in(plan, limit, allowed.map(|rows| &rows.0[0]));
            }
            let fetch = plan.pool(limit, allowed.map(PartRows::len));
            let statistics = self.statistics(plan)?;
            let mut candidates = Vec::new();
            for (i, part) in self.parts.iter().enumerate() {
                unless(stop)?;
                let rows = allowed.map(|rows| &rows.0[i]).or(part.rows());
                candidates.extend(part.shard.ranked(plan, fetch, rows, Some(&statistics))?);
            }
            candidates.sort_by(|a, b| order(b.score, a.score, a, b));
            candidates.truncate(fetch);
            plan.finish(candidates, limit, fetch, &|id| self.record(id))
        }

        fn statistics(&self, plan: &LexicalPlan) -> Result<Statistics, Error> {
            let mut statistics = Statistics {
                passages: self.passages,
                tokens: self.tokens,
                doc_freq: HashMap::new(),
            };
            for term in plan.terms.iter().chain(plan.phrases.iter().flatten()) {
                if statistics.doc_freq.contains_key(&term.text) {
                    continue;
                }
                let mut found = 0;
                for part in &self.parts {
                    let excluded = part.remaining.as_ref();
                    let excluded = excluded
                        .and_then(|r| r.excluded_doc_freq.get(&term.text))
                        .copied()
                        .unwrap_or(0);
                    found += less(part.shard.doc_freq(&term.text)?, excluded)?;
                }
                statistics.doc_freq.insert(term.text.clone(), found);
            }
            Ok(statistics)
        }

        /// As [`OpenShard::vector_candidates_in`], over every part.
        pub fn vector_candidates_in(
            &self,
            embedding: &[f32],
            limit: usize,
            allowed: Option<&PartRows>,
            stop: &dyn Fn() -> bool,
        ) -> Result<CandidateBatch, Error> {
            let mut batches = Vec::with_capacity(self.parts.len());
            for (i, part) in self.parts.iter().enumerate() {
                unless(stop)?;
                let rows = allowed.map(|rows| &rows.0[i]).or(part.rows());
                let rows = rows.map(Arc::as_ref);
                batches.push(part.shard.nearest(embedding, limit, rows)?);
            }
            if batches.len() == 1 {
                return Ok(batches.remove(0));
            }
            let diagnostics =
                CandidateDiagnostics::of_parts(limit, batches.iter().map(|b| &b.diagnostics));
            let mut candidates: Vec<_> = batches.into_iter().flat_map(|b| b.candidates).collect();
            candidates.sort_by(|a, b| order(a.score, b.score, a, b));
            candidates.truncate(limit);
            Ok(CandidateBatch {
                candidates,
                diagnostics,
            })
        }
    }

    /// Ends a search between two parts when nobody waits for it any more.
    fn unless(stop: &dyn Fn() -> bool) -> Result<(), Error> {
        if stop() {
            let ended = std::io::Error::new(std::io::ErrorKind::Interrupted, "nobody waits for it");
            return Err(Error::Io(ended));
        }
        Ok(())
    }

    /// The figure of a part without the share of its excluded documents.
    fn less(all: u64, excluded: u64) -> Result<u64, Error> {
        all.checked_sub(excluded).ok_or_else(|| {
            Error::Integrity(format!(
                "a part counts {all} words, its excluded documents {excluded}"
            ))
        })
    }

    fn order(first: f32, second: f32, a: &Candidate, b: &Candidate) -> Ordering {
        first
            .partial_cmp(&second)
            .unwrap_or(Ordering::Equal)
            .then_with(|| a.chunk_id.cmp(&b.chunk_id))
    }

    /// A document whose passages counted in two parts would appear twice, or in
    /// two states.
    fn only_once(parts: &[Part]) -> Result<(), Error> {
        let mut seen: HashSet<&str> = HashSet::new();
        for part in parts {
            let own = part.shard.table().sources_in(part.rows().map(Arc::as_ref));
            if let Some(twice) = own.iter().find(|id| seen.contains(*id)) {
                return Err(Error::Integrity(format!(
                    "document {twice:?} counts in two parts"
                )));
            }
            seen.extend(own);
        }
        Ok(())
    }
}
