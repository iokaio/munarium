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
//!
//! The parts of one index can also be open in several places. Each place gives
//! the figures and the best passages of its parts, and [`merge_words`] and
//! [`merge_nearest`] make of them what one place with all parts would find.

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

fn manifest_of(
    store: &dyn ArtifactStore,
    artifact_id: &str,
    reader: &ReaderCapabilities,
    limits: &Limits,
) -> Result<ArtifactManifest, Error> {
    let bytes = store.get_component(MANIFEST, None)?;
    crate::verify::verify_manifest_bytes(&bytes, artifact_id)?;
    let manifest: ArtifactManifest = serde_json::from_slice(&bytes)
        .map_err(|e| Error::Invalid(format!("manifest does not parse: {e}")))?;
    validate_manifest(&manifest, reader, limits)?;
    Ok(manifest)
}

/// `None` if the artifact does not have it.
fn small_component(
    store: &dyn ArtifactStore,
    manifest: &ArtifactManifest,
    path: &str,
) -> Result<Option<Vec<u8>>, Error> {
    let Some(component) = manifest.components.iter().find(|c| c.path == path) else {
        return Ok(None);
    };
    let bytes = store.get_component(path, None)?;
    verify_component(component, &bytes)?;
    Ok(Some(bytes))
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
        let manifest = manifest_of(store, artifact_id, reader, limits)?;
        let read = |path| small_component(store, &manifest, path);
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

/// What the head says about its whole index, without the passages of the head.
#[cfg(feature = "lexical-tantivy")]
#[derive(Debug, Clone)]
pub struct IndexList {
    head_id: String,
    head_passages: u64,
    dimensions: Option<u32>,
    lexical: bool,
    parts: Vec<PartRef>,
    /// As in [`PartList`]. `None` if the head is the whole index.
    passages: Option<u64>,
}

#[cfg(feature = "lexical-tantivy")]
impl IndexList {
    /// The components that [`Self::read`] needs. They are small, and the head
    /// itself can be large.
    pub const COMPONENTS: [&str; 2] = [MANIFEST, PART_LIST];

    /// Read and verify the list.
    pub fn read(
        store: &dyn ArtifactStore,
        head_id: &str,
        reader: &ReaderCapabilities,
        limits: &Limits,
    ) -> Result<Self, Error> {
        let manifest = manifest_of(store, head_id, reader, limits)?;
        let list = small_component(store, &manifest, PART_LIST)?;
        let list = list.map(|bytes| from_bytes(&bytes)).transpose()?;
        Ok(Self {
            head_id: head_id.to_string(),
            head_passages: manifest.counts.chunks,
            dimensions: manifest.counts.dimensions,
            lexical: manifest
                .components
                .iter()
                .any(|c| c.path == crate::shard::LEXICAL_INDEX),
            passages: list.as_ref().map(|list| list.passages),
            parts: list.map_or_else(Vec::new, |list| list.parts),
        })
    }

    /// Every artifact of the index, the head first.
    pub fn artifact_ids(&self) -> impl Iterator<Item = &str> {
        let parts = self.parts.iter().map(|part| part.artifact_id.as_str());
        std::iter::once(self.head_id.as_str()).chain(parts)
    }

    /// Passages of the whole index that count.
    pub fn passages(&self) -> u64 {
        self.passages.unwrap_or(self.head_passages)
    }
}

#[cfg(feature = "lexical-tantivy")]
pub use open::{merge_nearest, merge_words, FoundWords, OpenParts, PartRows, Scored};

#[cfg(feature = "lexical-tantivy")]
mod open {
    use std::cmp::Ordering;
    use std::collections::{HashMap, HashSet};
    use std::sync::Arc;

    use crate::canonical::canonical_sha256;
    use crate::diagnostics::{CandidateBatch, CandidateDiagnostics};
    use crate::documents::{DocumentRestriction, RowSet};
    use crate::lexical::{LexicalPlan, Statistics};
    use crate::parts::IndexList;
    use crate::records::ChunkRecord;
    use crate::shard::OpenShard;
    use crate::vector::Candidate;
    use crate::Error;

    impl IndexList {
        fn of(head: &OpenShard) -> Self {
            Self {
                head_id: head.artifact_id.clone(),
                head_passages: head.passages() as u64,
                dimensions: head.manifest.counts.dimensions,
                lexical: head.has_lexical(),
                parts: head.parts().to_vec(),
                passages: head.index_passages(),
            }
        }
    }

    /// What the excluded documents of a part take away from it.
    #[derive(Debug)]
    struct Remaining {
        rows: Arc<RowSet>,
        excluded_tokens: u64,
        excluded_doc_freq: HashMap<String, u64>,
    }

    #[derive(Debug)]
    struct Part {
        /// Its place in [`IndexList::artifact_ids`].
        at: usize,
        shard: Arc<OpenShard>,
        /// `None` if every passage counts.
        remaining: Option<Remaining>,
    }

    impl Part {
        fn open(at: usize, shard: Arc<OpenShard>, excluded: &[String]) -> Result<Self, Error> {
            if excluded.is_empty() {
                return Ok(Self {
                    at,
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
                at,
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

    /// A passage that matches words, before its demotion.
    #[derive(Debug, Clone, PartialEq)]
    pub struct Scored {
        pub chunk_id: String,
        /// The score that it has in the whole index.
        pub score: f32,
        /// What the demotions of the plan make of the score.
        pub factor: f32,
    }

    /// The best passages by words among some parts of an index.
    #[derive(Debug, Clone, Default, PartialEq)]
    pub struct FoundWords {
        pub passages: Vec<Scored>,
        /// How many were asked from the parts, and how many they found.
        pub asked: usize,
        pub found: usize,
    }

    /// Of every matching passage, the best `limit` after demotion, as if all
    /// parts were in one place. `filtered` says whether a filter was applied.
    pub fn merge_words(
        plan: &LexicalPlan,
        limit: usize,
        filtered: bool,
        found: impl IntoIterator<Item = FoundWords>,
    ) -> CandidateBatch {
        let (mut all, mut asked, mut seen) = (Vec::new(), 0, 0);
        for one in found {
            all.extend(one.passages);
            asked += one.asked;
            seen += one.found;
        }
        // Without a filter a demoted passage can only be replaced by one of a
        // pool, which the scores before the demotion decide.
        if !plan.demotes_all(filtered) {
            asked = plan.pool(limit, None);
            best(&mut all, asked, |s| s.score);
            seen = all.len();
        }
        best(&mut all, limit, |s| s.score * s.factor);
        let mut diagnostics = CandidateDiagnostics::returned(limit, seen, all.len());
        diagnostics.candidate_limit = asked;
        let candidates = all.into_iter().map(|s| Candidate {
            score: s.score * s.factor,
            chunk_id: s.chunk_id,
        });
        CandidateBatch {
            candidates: candidates.collect(),
            diagnostics,
        }
    }

    fn best(passages: &mut Vec<Scored>, limit: usize, score: impl Fn(&Scored) -> f32) {
        passages.sort_by(|a, b| order(score(b), score(a), &a.chunk_id, &b.chunk_id));
        passages.truncate(limit);
    }

    /// The nearest `limit` passages of several searches over other parts.
    pub fn merge_nearest(limit: usize, mut batches: Vec<CandidateBatch>) -> CandidateBatch {
        if batches.len() == 1 {
            return batches.remove(0);
        }
        let diagnostics =
            CandidateDiagnostics::of_parts(limit, batches.iter().map(|b| &b.diagnostics));
        let mut candidates: Vec<_> = batches.into_iter().flat_map(|b| b.candidates).collect();
        candidates.sort_by(|a, b| order(a.score, b.score, &a.chunk_id, &b.chunk_id));
        candidates.truncate(limit);
        CandidateBatch {
            candidates,
            diagnostics,
        }
    }

    /// An index, or those of its parts that are in this place.
    #[derive(Debug)]
    pub struct OpenParts {
        parts: Vec<Part>,
        /// Whether every part is here.
        whole: bool,
        reading: Option<String>,
        index_passages: u64,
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
            let list = IndexList::of(&head);
            let others = others.into_iter().enumerate();
            let held = std::iter::once((0, head)).chain(others.map(|(i, s)| (i + 1, s)));
            let open = Self::open_some(&list, held.collect())?;
            // A part can itself be an older head. Its own list does not count,
            // so the number tells whether this list names everything.
            if let Some(expected) = list.passages.filter(|n| *n != open.passages) {
                return Err(Error::Integrity(format!(
                    "the index has {expected} passages, its parts have {}",
                    open.passages
                )));
            }
            Ok(open)
        }

        /// Some artifacts of an index, each with its place in
        /// [`IndexList::artifact_ids`], in ascending order. A document that
        /// counts in two parts is found only if both are here. The build of an
        /// index looks at all parts, and an index never changes.
        pub fn open_some(
            list: &IndexList,
            held: Vec<(usize, Arc<OpenShard>)>,
        ) -> Result<Self, Error> {
            if held.is_empty() || !held.is_sorted_by(|a, b| a.0 < b.0) {
                return Err(Error::Invalid("no parts, or parts not in order".into()));
            }
            let whole = held.len() == list.parts.len() + 1;
            let reading = Arc::clone(&held[0].1);
            let alone = whole && held.len() == 1;
            let mut parts = Vec::with_capacity(held.len());
            for (at, shard) in held {
                let same = shard.reading().is_some() && shard.reading() == reading.reading();
                if !same && !alone {
                    return Err(Error::Invalid(format!(
                        "part {} was analyzed or embedded otherwise than the head",
                        shard.artifact_id
                    )));
                }
                let (id, passages, excluded) = match at.checked_sub(1) {
                    None => (&list.head_id, list.head_passages, [].as_slice()),
                    Some(at) => {
                        let named = list.parts.get(at).ok_or_else(|| {
                            Error::Invalid(format!("the head lists no part {}", at + 1))
                        })?;
                        (&named.artifact_id, named.passages, &named.excluded[..])
                    }
                };
                if *id != shard.artifact_id || passages != shard.passages() as u64 {
                    return Err(Error::Invalid(format!(
                        "part {id} was listed, {} was opened",
                        shard.artifact_id
                    )));
                }
                if (shard.manifest.counts.dimensions, shard.has_lexical())
                    != (list.dimensions, list.lexical)
                {
                    return Err(Error::Invalid(format!(
                        "part {id} has vectors of another size than the head, or no index of words"
                    )));
                }
                parts.push(Part::open(at, shard, excluded)?);
            }
            if parts.len() > 1 {
                only_once(&parts)?;
            }
            let (mut passages, mut tokens) = (0, 0);
            for part in &parts {
                let excluded = part.remaining.as_ref();
                passages += excluded.map_or(part.shard.passages(), |r| r.rows.len()) as u64;
                if list.lexical {
                    let excluded = excluded.map_or(0, |r| r.excluded_tokens);
                    tokens += less(part.shard.lexical_tokens()?, excluded)?;
                }
            }
            let remaining = parts.iter().filter_map(|part| part.remaining.as_ref());
            let held = remaining.map(|r| {
                let words: usize = r.excluded_doc_freq.keys().map(|w| w.len() + 40).sum();
                words + r.rows.resident_bytes()
            });
            let resident_bytes = held.sum::<usize>() as u64;
            Ok(Self {
                parts,
                whole,
                reading: reading.reading().map(canonical_sha256).transpose()?,
                index_passages: list.passages(),
                passages,
                tokens,
                resident_bytes,
            })
        }

        /// Whether every part of the index is here. Otherwise the searches find
        /// passages of the parts that are, and [`merge_words`] and
        /// [`merge_nearest`] put them together with those of the others.
        pub fn is_whole(&self) -> bool {
            self.whole
        }

        /// Names how the text of the parts was analyzed and embedded. Parts in
        /// several places must have the same one, or their answers do not fit
        /// together. `None` if a single artifact does not say.
        pub fn reading(&self) -> Option<&str> {
            self.reading.as_deref()
        }

        /// The passages that the whole index has, as its head says.
        pub fn index_passages(&self) -> u64 {
            self.index_passages
        }

        /// The only artifact of an index in one part.
        fn only(&self) -> Option<&OpenShard> {
            match self.parts.as_slice() {
                [part] if self.whole => Some(&part.shard),
                _ => None,
            }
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
            // Every part was analyzed as the head was.
            self.parts[0].shard.analyze(text)
        }

        /// The searchable passage with this id.
        pub fn record(&self, chunk_id: &str) -> Result<Option<ChunkRecord>, Error> {
            Ok(self.find(chunk_id)?.map(|(_, record)| record))
        }

        /// As [`Self::record`], with the place of its artifact in
        /// [`IndexList::artifact_ids`].
        pub fn find(&self, chunk_id: &str) -> Result<Option<(usize, ChunkRecord)>, Error> {
            for part in &self.parts {
                if let Some((row, record)) = part.shard.row(chunk_id)? {
                    if part.rows().is_none_or(|rows| rows.contains(row)) {
                        return Ok(Some((part.at, record)));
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
            if !self.whole {
                return Err(Error::Invalid(
                    "only some parts of the index are here; merge them with the others".into(),
                ));
            }
            let statistics = self.statistics(plan)?;
            let found = self.find_words(plan, limit, allowed, &statistics, stop)?;
            Ok(merge_words(plan, limit, allowed.is_some(), [found]))
        }

        /// What these parts give to [`merge_words`]. `statistics` are those of
        /// the whole index, and the same for all its parts.
        pub fn find_words(
            &self,
            plan: &LexicalPlan,
            limit: usize,
            allowed: Option<&PartRows>,
            statistics: &Statistics,
            stop: &dyn Fn() -> bool,
        ) -> Result<FoundWords, Error> {
            let asked = plan.pool(limit, allowed.map(PartRows::len));
            let mut passages = Vec::new();
            for (i, part) in self.parts.iter().enumerate() {
                unless(stop)?;
                let rows = allowed.map(|rows| &rows.0[i]).or(part.rows());
                let found = part.shard.ranked(plan, asked, rows, Some(statistics))?;
                passages.extend(found.into_iter().map(|c| Scored {
                    chunk_id: c.chunk_id,
                    score: c.score,
                    factor: 1.0,
                }));
            }
            best(&mut passages, asked, |s| s.score);
            let found = passages.len();
            if !plan.demotions.is_empty() {
                let factor = plan.factor_of();
                for passage in &mut passages {
                    if let Some(record) = self.record(&passage.chunk_id)? {
                        passage.factor = factor(&record.text);
                    }
                }
            }
            if plan.demotes_all(allowed.is_some()) {
                best(&mut passages, limit, |s| s.score * s.factor);
            }
            Ok(FoundWords {
                passages,
                asked,
                found,
            })
        }

        /// The figures of these parts about the words of the plan.
        pub fn statistics(&self, plan: &LexicalPlan) -> Result<Statistics, Error> {
            let mut statistics = Statistics {
                passages: self.passages,
                tokens: self.tokens,
                doc_freq: HashMap::new(),
            };
            for term in plan.words() {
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
            Ok(merge_nearest(limit, batches))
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

    fn order(first: f32, second: f32, a: &str, b: &str) -> Ordering {
        first
            .partial_cmp(&second)
            .unwrap_or(Ordering::Equal)
            .then_with(|| a.cmp(b))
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
