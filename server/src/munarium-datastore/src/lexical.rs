// SPDX-License-Identifier: Apache-2.0
//! The Tantivy lexical adapter.
//!
//! Uses Tantivy through its **public crate API** only — no `columnar`, no
//! `sstable`, no private internals (§6.1). A fork is a later, evidence-based
//! decision; this is the seam that makes one unnecessary for now.
//!
//! ## Why the query is a plan, not a string
//!
//! `LexicalPlan` arrives already expanded, normalized and demoted. No backend
//! re-derives any of that from a string, so PostgreSQL and Tantivy answer the
//! *same* question and a difference between them is attributable to the engine
//! — which is the only thing shadow mode can measure. The plan type is defined
//! HERE rather than imported, because this crate must not depend on
//! `munarium-core`; the coordinator translates between the two.
//!
//! ## Positions, from day one
//!
//! The schema indexes with positions even though nothing here needs them yet.
//! The current phrase and substring demotions read positions, and an artifact
//! built without them could not serve those rules without a rebuild — a
//! decision that would be discovered at cutover rather than at build.
//!
//! ## v1 storage: one archived component
//!
//! Tantivy writes many files. They are archived into a single `lexical/` blob
//! so the manifest lists one component with one hash, and open materializes
//! them into a scratch directory. That trades memory for simplicity, which is
//! the right trade while whole-artifact hydration is the serving path anyway;
//! the `Directory`-backed range-read path is explicitly a stage 10 experiment.

use std::collections::HashMap;
use std::io::Write;
use std::path::Path;
use std::sync::Arc;

use tantivy::collector::TopDocs;
use tantivy::query::{Bm25StatisticsProvider, BooleanQuery, Occur, PhraseQuery, Query, TermQuery};
use tantivy::schema::{
    Field, IndexRecordOption, Schema, TextFieldIndexing, TextOptions, STORED, STRING,
};
use tantivy::tokenizer::{LowerCaser, RemoveLongFilter, StopWordFilter, TextAnalyzer};
use tantivy::{Index, IndexReader, ReloadPolicy, TantivyDocument, Term};

use crate::documents::RowSet;
use crate::records::ChunkRecord;
use crate::vector::Candidate;
use crate::Error;

/// The tokenizer this adapter registers and the analyzer contract it claims.
///
/// Recorded in the `BuildSpec`, so it is part of the LOGICAL identity: changing
/// it produces a new logical version that must be activated like any corpus
/// change (the §5.1 V1 decision). Naming it here keeps the claim and the code
/// in one place.
pub const TOKENIZER_ID: &str = "munarium_en";

/// The analyzer CONTRACT version, recorded in every `BuildSpec`'s
/// `lexical_analysis.contract_version` — part of the LOGICAL identity.
///
/// 1 was `SimpleTokenizer` + the pg16 stop list + Snowball. 2 replaced the
/// tokenizer with the classifying [`crate::tokenizer::MunariumTokenizer`]
/// (stage 5 analyzer-parity work): numbers, signed numbers, dotted chains,
/// scientific notation, digit/slash serials and hyphenated compounds now
/// tokenize as the PostgreSQL oracle records. An index built under 2 answers
/// number-shaped queries differently from one built under 1, which is exactly
/// why the version is in the hashed identity.
pub const ANALYZER_CONTRACT_VERSION: u32 = 2;

/// The Tantivy revision this adapter is built against.
///
/// Recorded in the `ArtifactBuildPlan`, so it is part of the PHYSICAL identity:
/// an engine upgrade produces a new `artifact_id` for the same logical version,
/// which is the property the logical/physical split exists to provide. Read from
/// the linked library rather than written by hand, so a dependency bump cannot
/// leave a stale revision stamped on every artifact it produces.
pub fn engine_revision() -> &'static str {
    tantivy::version_string()
}

/// SHA-256 over the stop-term list, as the `BuildSpec` carries it.
///
/// The spec references the list by name AND by hash, because a reference alone
/// would let the list change under a fixed logical id. Computed from the
/// embedded array rather than from the fixture file, so it describes what the
/// analyzer actually applied.
pub fn stop_terms_sha256() -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    for w in PG_ENGLISH_STOP_WORDS {
        h.update(w.as_bytes());
        h.update(b"\n");
    }
    hex::encode(h.finalize())
}

/// PostgreSQL 16's `english.stop`, verbatim.
///
/// Extracted from a running pg16 with
/// `cat "$(pg_config --sharedir)/tsearch_data/english.stop"` and committed as
/// `tests/fixtures/lexical-compat/pg16-english.stop`; this array is that
/// file. Embedded rather than read at runtime so the analyzer has no filesystem
/// dependency, and checked against the committed fixture by a test, so the two
/// cannot drift.
pub(crate) use crate::stopwords::PG_ENGLISH_STOP_WORDS;

/// Build the Munarium English analyzer.
///
/// Tantivy's stock `en_stem` lowercases and stems but does **not** remove stop
/// words, which the stage 0 oracle caught immediately: PostgreSQL reduces "the
/// and of to a an is are was were" to nothing, while `en_stem` produced ten
/// terms. That is a defect rather than a difference — an all-stop-word query
/// would match documents, and every stop word would generate candidates.
///
/// The pipeline mirrors PostgreSQL's `english` configuration in the order that
/// matters: split, bound token length, lowercase, drop stop words, stem. What
/// it deliberately does NOT reproduce is PostgreSQL's token CLASSIFICATION —
/// URLs, hosts, file paths, versions and hyphenated compounds emitted as whole
/// tokens and parts. Those differences are measured in
/// `tests/lexical_parity.rs` and recorded rather than silently accepted.
fn munarium_en() -> TextAnalyzer {
    TextAnalyzer::builder(crate::tokenizer::MunariumTokenizer)
        // 255 is Tantivy's own convention and comfortably above PostgreSQL's
        // 2047-byte lexeme limit for anything a real corpus produces; a token
        // longer than this is a hash or an encoding accident, not a word.
        .filter(RemoveLongFilter::limit(255))
        .filter(LowerCaser)
        // PostgreSQL's OWN stop list, not Tantivy's. They are not the same:
        // Tantivy's built-in English list omits words PostgreSQL drops -- "what"
        // and "did" among them -- so a query like "What cities did George
        // Washington visit?" would carry two high-frequency terms here that the
        // reference engine discards. The list is the 127-word Snowball file
        // shipped with pg16, extracted from the running server rather than
        // typed from memory, and committed beside the oracle it belongs to.
        .filter(StopWordFilter::remove(
            PG_ENGLISH_STOP_WORDS.iter().map(|w| w.to_string()),
        ))
        .filter(crate::tokenizer::WordOnlyStemmer)
        .build()
}

/// Register the analyzer on an index. Must be called on BOTH build and open:
/// the schema stores the tokenizer's NAME, never its definition, so an index
/// opened without registering it fails at query time rather than at open.
/// The words that an index of this release makes of a text. An older index can
/// make others: [`crate::parts::OpenParts::analyze`] asks the index itself.
pub fn words_of(text: &str) -> Vec<String> {
    tokens_of(&mut munarium_en(), text)
}

fn tokens_of(analyzer: &mut TextAnalyzer, text: &str) -> Vec<String> {
    let mut stream = analyzer.token_stream(text);
    let mut out = Vec::new();
    while stream.advance() {
        out.push(stream.token().text.clone());
    }
    out
}

fn register_tokenizer(index: &Index) {
    index.tokenizers().register(TOKENIZER_ID, munarium_en());
}

/// A term in a plan, with where it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanTerm {
    pub text: String,
    /// `true` when an expansion rule or a model added it rather than the user
    /// typing it. Carried so diagnostics can say WHY a hit matched.
    pub expanded: bool,
}

impl PlanTerm {
    pub fn user(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            expanded: false,
        }
    }
    pub fn expanded(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            expanded: true,
        }
    }
}

/// A structured lexical query.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LexicalPlan {
    pub terms: Vec<PlanTerm>,
    /// Phrase groups, each requiring adjacency — which is why the schema
    /// carries positions.
    pub phrases: Vec<Vec<PlanTerm>>,
    /// Multiplier applied to a hit whose text contains the marker. Below 1.0
    /// demotes. Applied AFTER scoring, on the bounded candidate pool.
    pub demotions: Vec<Demotion>,
    /// 1 = any term makes a candidate; 2 = at least two must match.
    pub minimum_should_match: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Demotion {
    pub contains: String,
    pub multiplier: f32,
}

impl LexicalPlan {
    pub(crate) fn words(&self) -> impl Iterator<Item = &PlanTerm> {
        self.terms.iter().chain(self.phrases.iter().flatten())
    }

    /// What the demotions make of the score of a passage with this text.
    pub(crate) fn factor_of(&self) -> impl Fn(&str) -> f32 {
        // The markers are lowercased once, not once per candidate per rule:
        // this runs on the request path over the widened candidate pool.
        let markers: Vec<(String, f32)> = self
            .demotions
            .iter()
            .map(|d| (d.contains.to_lowercase(), d.multiplier))
            .collect();
        move |text| {
            let lower = text.to_lowercase();
            // The STRONGEST demotion wins (the minimum multiplier), matching the
            // PostgreSQL path's `MIN(multiplier)` -- so two rules cannot compound
            // into a penalty neither one expressed.
            let hit = markers.iter().filter(|(m, _)| lower.contains(m.as_str()));
            hit.fold(1.0f32, |factor, (_, multiplier)| factor.min(*multiplier))
        }
    }

    /// Whether the demotions apply to every passage that matches, and not only
    /// to a pool of the best. With a filter the number of those is known.
    pub(crate) fn demotes_all(&self, filtered: bool) -> bool {
        filtered && !self.demotions.is_empty()
    }

    /// How many passages to fetch for `limit` results. With `allowed` only that
    /// many passages are permitted.
    ///
    /// Over-fetch when demotions are in play: a demoted hit that would
    /// have made the top-k must be able to fall out of it, and one just
    /// below the cut must be able to rise into it. Fetching exactly
    /// `limit` and demoting afterwards can only reorder WITHIN the top-k,
    /// which is a no-op on the boundary demotion exists to move — and the
    /// PostgreSQL path demotes over its whole candidate pool, so anything
    /// less here is recorded by the shadow comparison as an engine
    /// difference that is really a truncation.
    pub(crate) fn pool(&self, limit: usize, allowed: Option<usize>) -> usize {
        match allowed {
            _ if self.demotions.is_empty() => limit,
            Some(permitted) => permitted,
            None => limit.saturating_mul(4).max(10),
        }
    }

    /// Demote within the pool, then cut it to `limit`.
    pub(crate) fn finish(
        &self,
        mut pool: Vec<Candidate>,
        limit: usize,
        fetch: usize,
        record: &dyn Fn(&str) -> Result<Option<ChunkRecord>, Error>,
    ) -> Result<crate::diagnostics::CandidateBatch, Error> {
        // Sorts by the changed scores in the engine's order: score descending,
        // then chunk id.
        let failed = std::cell::RefCell::new(None);
        apply_demotions(&mut pool, self, &|id| match record(id) {
            Ok(record) => record.map(|r| r.text),
            Err(e) => {
                failed.replace(Some(e));
                None
            }
        });
        if let Some(e) = failed.into_inner() {
            return Err(e);
        }
        let fetched = pool.len();
        pool.truncate(limit);
        let mut diagnostics =
            crate::diagnostics::CandidateDiagnostics::returned(limit, fetched, pool.len());
        diagnostics.candidate_limit = fetch;
        Ok(crate::diagnostics::CandidateBatch {
            candidates: pool,
            diagnostics,
        })
    }
}

/// The figures that BM25 needs about an index. Those of its parts add up to
/// those of the whole index, wherever the parts are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Statistics {
    /// Passages that count.
    pub passages: u64,
    /// The words of all of them.
    pub tokens: u64,
    /// For each word of a question, how many passages have it.
    pub doc_freq: HashMap<String, u64>,
}

impl Statistics {
    /// Add the figures of other parts. Both must be about the same words.
    pub fn add(&mut self, other: &Self) -> Result<(), Error> {
        let same = self.doc_freq.len() == other.doc_freq.len();
        if !same
            || other
                .doc_freq
                .keys()
                .any(|w| !self.doc_freq.contains_key(w))
        {
            return Err(Error::Invalid(
                "two figures of one index are about different words".into(),
            ));
        }
        let sum = |a: u64, b: u64| {
            a.checked_add(b)
                .ok_or_else(|| Error::Integrity("the figures of an index are too large".into()))
        };
        self.passages = sum(self.passages, other.passages)?;
        self.tokens = sum(self.tokens, other.tokens)?;
        for (word, found) in &mut self.doc_freq {
            *found = sum(*found, other.doc_freq[word])?;
        }
        Ok(())
    }

    /// Whether every word of the plan has its figure.
    pub fn cover(&self, plan: &LexicalPlan) -> bool {
        plan.words()
            .all(|term| self.doc_freq.contains_key(&term.text))
    }
}

impl Bm25StatisticsProvider for Statistics {
    fn total_num_tokens(&self, _field: Field) -> tantivy::Result<u64> {
        Ok(self.tokens)
    }

    fn total_num_docs(&self) -> tantivy::Result<u64> {
        Ok(self.passages)
    }

    fn doc_freq(&self, term: &Term) -> tantivy::Result<u64> {
        let text = term.value().as_str().and_then(|t| self.doc_freq.get(t));
        text.copied().ok_or_else(|| {
            tantivy::TantivyError::InternalError("a term without its frequency".into())
        })
    }
}

/// Produces lexical candidates. Separate from `VectorIndex` so either adapter
/// can be replaced without touching the other, and so neither can hide fusion.
pub trait LexicalIndex: Send + Sync {
    fn lexical_candidates(&self, plan: &LexicalPlan, limit: usize)
        -> Result<Vec<Candidate>, Error>;
    fn num_docs(&self) -> u64;
}

/// A passage's row, for filters. Absent from artifacts of 1.6.0 and earlier,
/// whose reader ignores it.
const ROW: &str = "row";

fn schema() -> (Schema, Field, Field, Field) {
    let mut b = Schema::builder();
    // Positions are indexed unconditionally -- see the module header.
    let text_options = TextOptions::default().set_indexing_options(
        TextFieldIndexing::default()
            .set_tokenizer(TOKENIZER_ID)
            .set_index_option(IndexRecordOption::WithFreqsAndPositions),
    );
    let chunk_id = b.add_text_field("chunk_id", STRING | STORED);
    let text = b.add_text_field("text", text_options);
    let row = b.add_u64_field(ROW, tantivy::schema::FAST);
    let schema = b.build();
    (schema, chunk_id, text, row)
}

/// A simple archive: repeated (name length, name, byte length, bytes).
///
/// Deliberately not tar or zip: a format with no compression, no metadata and
/// no symlinks has no decompression bomb and no path-traversal surface, and
/// this one is read from an untrusted store.
fn archive(dir: &Path) -> Result<Vec<u8>, Error> {
    let mut out = Vec::new();
    write_archive(dir, &mut out)?;
    Ok(out)
}

pub(crate) fn write_archive(dir: &Path, mut out: impl Write) -> Result<(), Error> {
    let mut entries = Vec::new();
    for e in std::fs::read_dir(dir)? {
        let e = e?;
        if !e.file_type()?.is_file() {
            continue;
        }
        let name = e.file_name().to_string_lossy().to_string();
        // Tantivy's lock files are process state, not index content: present
        // or absent depending on what the builder was doing, and including
        // them would make two byte-identical builds produce different
        // archives and therefore different `artifact_id`s. Skipped here, at
        // the one place names are read, rather than by round-tripping the
        // whole archive through a second scratch directory afterwards.
        if name.ends_with(".lock") {
            continue;
        }
        entries.push((name, e.path()));
    }
    // Sorted so the archive is a function of the directory CONTENTS rather than
    // of readdir order. That is all sorting can buy here: Tantivy names each
    // segment with a fresh UUID, so two builds of identical records produce
    // differently-named files and therefore different archive bytes. Measured,
    // not assumed -- see `two_builds_do_not_produce_identical_bytes`.
    entries.sort_by(|a, b| a.0.cmp(&b.0));

    out.write_all(&(entries.len() as u32).to_le_bytes())?;
    for (name, path) in entries {
        let mut file = std::fs::File::open(path)?;
        let len = file.metadata()?.len();
        out.write_all(&(name.len() as u32).to_le_bytes())?;
        out.write_all(name.as_bytes())?;
        out.write_all(&len.to_le_bytes())?;
        if std::io::copy(&mut file, &mut out)? != len {
            return Err(Error::Integrity(
                "lexical file length changed during seal".into(),
            ));
        }
    }
    Ok(())
}

/// A single worker with a byte- and count-bounded document queue. Each
/// commit drains the queue. Keep its segments separate: a force-merge can
/// require corpus-sized working state even if document admission is bounded.
pub(crate) struct BoundedLexicalWriter {
    writer: tantivy::IndexWriter,
    fields: (Field, Field, Field),
    row: u64,
    queued_bytes: usize,
    queued_docs: usize,
    batches: usize,
}

impl BoundedLexicalWriter {
    const BATCH_BYTES: usize = 4 * 1024 * 1024;
    const BATCH_DOCS: usize = 1024;
    const MAX_BATCHES: usize = 4096;

    #[cfg(test)]
    pub(crate) fn queued_bytes(&self) -> usize {
        self.queued_bytes
    }

    pub(crate) fn new(dir: &Path) -> Result<Self, Error> {
        let (schema, chunk, text, row) = schema();
        let index = Index::create_in_dir(dir, schema)
            .map_err(|e| Error::Invalid(format!("tantivy index create: {e}")))?;
        register_tokenizer(&index);
        let writer = index
            .writer_with_num_threads(1, 50_000_000)
            .map_err(|e| Error::Invalid(format!("tantivy writer: {e}")))?;
        writer.set_merge_policy(Box::new(tantivy::merge_policy::NoMergePolicy));
        Ok(Self {
            writer,
            fields: (chunk, text, row),
            row: 0,
            queued_bytes: 0,
            queued_docs: 0,
            batches: 0,
        })
    }

    pub(crate) fn add(&mut self, record: &ChunkRecord) -> Result<bool, Error> {
        let bytes = record.chunk_id.len() + record.text.len();
        let committed =
            self.queued_bytes + bytes > Self::BATCH_BYTES || self.queued_docs == Self::BATCH_DOCS;
        if committed {
            self.commit()?;
        }
        let mut doc = TantivyDocument::default();
        doc.add_text(self.fields.0, &record.chunk_id);
        doc.add_text(self.fields.1, &record.text);
        doc.add_u64(self.fields.2, self.row);
        self.row += 1;
        self.writer
            .add_document(doc)
            .map_err(|e| Error::Invalid(format!("tantivy add: {e}")))?;
        self.queued_bytes += bytes;
        self.queued_docs += 1;
        Ok(committed)
    }

    fn commit(&mut self) -> Result<(), Error> {
        if self.batches == Self::MAX_BATCHES {
            return Err(Error::Limit("bounded lexical batch limit exceeded".into()));
        }
        self.writer
            .commit()
            .map_err(|e| Error::Invalid(format!("tantivy commit: {e}")))?;
        self.queued_bytes = 0;
        self.queued_docs = 0;
        self.batches += 1;
        Ok(())
    }

    pub(crate) fn finish(mut self) -> Result<usize, Error> {
        if self.queued_docs != 0 {
            self.commit()?;
        }
        let segments = self
            .writer
            .index()
            .searchable_segment_ids()
            .map_err(|e| Error::Invalid(format!("tantivy segments: {e}")))?;
        self.writer
            .wait_merging_threads()
            .map_err(|e| Error::Invalid(format!("tantivy writer join: {e}")))?;
        Ok(segments.len())
    }
}

fn unarchive(bytes: &[u8], dir: &Path) -> Result<(), Error> {
    use crate::bytes::{le_u32_at, le_u64_at, slice_at};
    let bad = |w: &str| Error::Integrity(format!("lexical archive: {w}"));
    let count = le_u32_at(bytes, 0).ok_or_else(|| bad("shorter than its header"))?;
    let mut pos = 4;
    for i in 0..count {
        let nlen =
            le_u32_at(bytes, pos).ok_or_else(|| bad(&format!("truncated before entry {i}")))?;
        pos += 4;
        let name = slice_at(bytes, pos, nlen as usize)
            .ok_or_else(|| bad(&format!("entry {i} name runs past the end")))?;
        let name = std::str::from_utf8(name)
            .map_err(|_| bad(&format!("entry {i} name is not UTF-8")))?
            .to_string();
        pos += name.len();
        // A name is a FILE name, never a path: the archive has no directories,
        // so anything path-shaped is either corruption or an attempt to escape.
        if name.is_empty()
            || name.contains('/')
            || name.contains('\\')
            || name.contains("..")
            || name.contains(':')
        {
            return Err(bad(&format!("entry {i} has a path-shaped name {name:?}")));
        }
        let blen = le_u64_at(bytes, pos)
            .ok_or_else(|| bad(&format!("truncated before entry {i} length")))?;
        pos += 8;
        let body = usize::try_from(blen)
            .ok()
            .and_then(|blen| slice_at(bytes, pos, blen))
            .ok_or_else(|| bad(&format!("entry {i} body runs past the end")))?;
        let mut f = std::fs::File::create(dir.join(&name))?;
        f.write_all(body)?;
        pos += body.len();
    }
    Ok(())
}

/// Build a Tantivy index over the records and return its archived bytes.
pub fn build(records: &[ChunkRecord]) -> Result<Vec<u8>, Error> {
    let scratch = tempfile::tempdir()?;
    let (schema, f_chunk, f_text, f_row) = schema();
    let index = Index::create_in_dir(scratch.path(), schema)
        .map_err(|e| Error::Invalid(format!("tantivy index create: {e}")))?;
    register_tokenizer(&index);
    let mut writer = index
        .writer(50_000_000)
        .map_err(|e| Error::Invalid(format!("tantivy writer: {e}")))?;
    // The ONLY merge in this build is the explicit force-merge below. With
    // the default LogMergePolicy, background merge threads race it: they can
    // consume segments between `searchable_segment_ids()` and `merge(...)`,
    // and the merge then names ids the SegmentManager no longer has —
    // "segments that were merged could not be found", found LIVE on the
    // 2026-08-31 dev cutover by the newspaper batches (large OCR corpora on
    // a replica that was also hydrating and serving; every smaller corpus
    // and every local build had too few segments to trigger a background
    // merge at all).
    writer.set_merge_policy(Box::new(tantivy::merge_policy::NoMergePolicy));
    for (row, r) in records.iter().enumerate() {
        let mut doc = TantivyDocument::default();
        doc.add_text(f_chunk, &r.chunk_id);
        doc.add_text(f_text, &r.text);
        doc.add_u64(f_row, row as u64);
        writer
            .add_document(doc)
            .map_err(|e| Error::Invalid(format!("tantivy add: {e}")))?;
    }
    writer
        .commit()
        .map_err(|e| Error::Invalid(format!("tantivy commit: {e}")))?;

    // Force-merge to ONE segment before sealing. The writer indexes on
    // multiple threads and each thread flushes its own segments, so even a
    // small corpus commits several — a thread-count-dependent number, which
    // means variable open cost and archive shape for identical content. An
    // immutable artifact is built once and read many times; paying the merge
    // at build is the right side of that trade. (ParadeDB's block-storage
    // write-up records segment proliferation as their first operational
    // problem in production — theirs from update-heavy workloads, ours would
    // have been from build parallelism; one segment closes both doors for an
    // artifact that never takes an update at all.)
    let segments = index
        .searchable_segment_ids()
        .map_err(|e| Error::Invalid(format!("tantivy segments: {e}")))?;
    if segments.len() > 1 {
        writer
            .merge(&segments)
            .wait()
            .map_err(|e| Error::Invalid(format!("tantivy merge: {e}")))?;
    }
    writer
        .wait_merging_threads()
        .map_err(|e| Error::Invalid(format!("tantivy merge join: {e}")))?;
    // `archive` leaves the lock files out: they are machine state, not index
    // content.
    archive(scratch.path())
}

/// An opened Tantivy index.
///
/// Holds the scratch directory alive: Tantivy mmaps its files, so the directory
/// must outlive every reader.
pub struct TantivyLexicalIndex {
    _scratch: tempfile::TempDir,
    index: Index,
    reader: IndexReader,
    f_chunk: Field,
    f_text: Field,
    has_rows: bool,
}

impl std::fmt::Debug for TantivyLexicalIndex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TantivyLexicalIndex")
            .field("docs", &self.num_docs())
            .finish_non_exhaustive()
    }
}

impl TantivyLexicalIndex {
    pub fn open(archive_bytes: &[u8]) -> Result<Self, Error> {
        let scratch = tempfile::tempdir()?;
        unarchive(archive_bytes, scratch.path())?;
        let index = Index::open_in_dir(scratch.path())
            .map_err(|e| Error::Integrity(format!("tantivy open: {e}")))?;
        register_tokenizer(&index);
        let schema = index.schema();
        let f_chunk = schema
            .get_field("chunk_id")
            .map_err(|_| Error::Integrity("lexical index has no chunk_id field".into()))?;
        let f_text = schema
            .get_field("text")
            .map_err(|_| Error::Integrity("lexical index has no text field".into()))?;
        let reader = index
            .reader_builder()
            .reload_policy(ReloadPolicy::Manual)
            .try_into()
            .map_err(|e| Error::Integrity(format!("tantivy reader: {e}")))?;
        Ok(Self {
            _scratch: scratch,
            index,
            reader,
            f_chunk,
            f_text,
            has_rows: schema.get_field(ROW).is_ok(),
        })
    }

    /// Analyze one string through the SAME tokenizer the index uses.
    ///
    /// Exposed because it is how the stage 0 lexical oracle gets measured: the
    /// question "what does Munarium do to this string" has to be answerable
    /// without reindexing a corpus to find out.
    /// How many segments the index holds. One, for anything `build` sealed —
    /// the property the build-time force-merge exists to provide.
    pub fn segment_count(&self) -> usize {
        self.reader.searcher().segment_readers().len()
    }

    pub fn analyze(&self, text: &str) -> Result<Vec<String>, Error> {
        Ok(self.analyzer()?(text))
    }

    /// [`Self::analyze`] for many texts.
    pub(crate) fn analyzer(&self) -> Result<impl FnMut(&str) -> Vec<String>, Error> {
        let mut analyzer = self
            .index
            .tokenizer_for_field(self.f_text)
            .map_err(|e| Error::Invalid(format!("tokenizer: {e}")))?;
        Ok(move |text: &str| tokens_of(&mut analyzer, text))
    }

    /// The tokens of all passages.
    pub(crate) fn tokens(&self) -> Result<u64, Error> {
        self.reader
            .searcher()
            .total_num_tokens(self.f_text)
            .map_err(|e| Error::Invalid(format!("tantivy statistics: {e}")))
    }

    /// How many passages hold the term.
    pub(crate) fn doc_freq(&self, term: &str) -> Result<u64, Error> {
        self.reader
            .searcher()
            .doc_freq(&Term::from_field_text(self.f_text, term))
            .map_err(|e| Error::Invalid(format!("tantivy statistics: {e}")))
    }
}

impl LexicalIndex for TantivyLexicalIndex {
    fn lexical_candidates(
        &self,
        plan: &LexicalPlan,
        limit: usize,
    ) -> Result<Vec<Candidate>, Error> {
        self.lexical_candidates_in(plan, limit, None, None)
    }

    fn num_docs(&self) -> u64 {
        self.reader.searcher().num_docs()
    }
}

/// The chunk id of a row.
pub(crate) type ChunkIdOf<'a> = dyn Fn(usize) -> Result<String, Error> + 'a;

impl TantivyLexicalIndex {
    pub(crate) fn lexical_candidates_in(
        &self,
        plan: &LexicalPlan,
        limit: usize,
        allowed: Option<(&Arc<RowSet>, &ChunkIdOf<'_>)>,
        statistics: Option<&Statistics>,
    ) -> Result<Vec<Candidate>, Error> {
        if plan.terms.is_empty() && plan.phrases.is_empty() {
            // A stop-only or empty query matches nothing. Returning an empty
            // list rather than an error mirrors what an empty tsquery does, so
            // a caller does not have to special-case it.
            return Ok(Vec::new());
        }
        let term_query = |t: &PlanTerm| -> Box<dyn Query> {
            Box::new(TermQuery::new(
                Term::from_field_text(self.f_text, &t.text),
                IndexRecordOption::WithFreqs,
            ))
        };

        let mut clauses: Vec<(Occur, Box<dyn Query>)> = Vec::new();
        if plan.minimum_should_match > 1 && plan.terms.len() >= 2 {
            // Tantivy 0.22's BooleanQuery has no minimum-should-match, so this
            // is emulated as the OR of every ANDed PAIR -- which is not a
            // workaround but the same construction PostgreSQL uses
            // (`pairs_tsquery`). Mirroring it keeps the two engines answering
            // the same question, which is the whole point of the parity work.
            //
            // Only "at least two" is expressible this way, and only two is
            // what the runbook grammar offers; a higher value would need
            // n-choose-k clauses and is refused rather than silently treated
            // as two.
            if plan.minimum_should_match > 2 {
                return Err(Error::Unsupported(format!(
                    "minimumShouldMatch {} is not supported; PostgreSQL and this adapter both express only 'at least two'",
                    plan.minimum_should_match
                )));
            }
            for (i, a) in plan.terms.iter().enumerate() {
                for b in &plan.terms[i + 1..] {
                    clauses.push((
                        Occur::Should,
                        Box::new(BooleanQuery::intersection(vec![
                            term_query(a),
                            term_query(b),
                        ])),
                    ));
                }
            }
        } else {
            for t in &plan.terms {
                clauses.push((Occur::Should, term_query(t)));
            }
        }

        for phrase in &plan.phrases {
            if phrase.len() < 2 {
                continue;
            }
            let terms: Vec<Term> = phrase
                .iter()
                .map(|t| Term::from_field_text(self.f_text, &t.text))
                .collect();
            clauses.push((Occur::Should, Box::new(PhraseQuery::new(terms))));
        }
        let mut query = BooleanQuery::new(clauses);
        if allowed.is_some_and(|(rows, _)| rows.is_empty()) {
            return Ok(Vec::new());
        }
        let by_row = allowed.filter(|_| self.has_rows);
        if let (Some((rows, chunk_id)), None) = (allowed, by_row) {
            // An older index knows its passages by id only. The constraint is
            // mandatory but contributes no BM25 score.
            let term = |row| Ok(Term::from_field_text(self.f_chunk, &chunk_id(row)?));
            let terms: Vec<Term> = rows.iter().map(term).collect::<Result<_, Error>>()?;
            let selected = tantivy::query::TermSetQuery::new(terms);
            let filter = tantivy::query::ConstScoreQuery::new(Box::new(selected), 0.0);
            query = BooleanQuery::new(vec![
                (Occur::Must, Box::new(query)),
                (Occur::Must, Box::new(filter)),
            ]);
        }

        let searcher = self.reader.searcher();
        // Exactly `limit` from the engine. The over-fetch that demotion needs
        // — a demoted hit falling out of the top-k, one just below the cut
        // rising into it — is the CALLER's (`OpenShard::lexical_candidates`),
        // which widens `limit` when the plan carries demotions and truncates
        // after applying them. Over-fetching here and truncating before
        // returning, as this once did, made demotion a no-op on exactly the
        // boundary it exists to move.
        let top = TopDocs::with_limit(limit.max(1));
        let own: &dyn Bm25StatisticsProvider = &searcher;
        let statistics = statistics.map_or(own, |s| s as &dyn Bm25StatisticsProvider);
        let found = match by_row {
            // The collector sees permitted passages only, so the limit counts
            // them alone, and the scores stay those of the whole index.
            Some((rows, _)) => {
                let rows = Arc::clone(rows);
                let permitted = move |row: u64| rows.contains(row as usize);
                let collector =
                    tantivy::collector::FilterCollector::new(ROW.to_string(), permitted, top);
                searcher.search_with_statistics_provider(&query, &collector, statistics)
            }
            None => searcher.search_with_statistics_provider(&query, &top, statistics),
        };
        let found = found.map_err(|e| Error::Invalid(format!("tantivy search: {e}")))?;

        let mut out = Vec::with_capacity(found.len());
        for (score, addr) in found {
            let doc: TantivyDocument = searcher
                .doc(addr)
                .map_err(|e| Error::Integrity(format!("tantivy doc fetch: {e}")))?;
            use tantivy::schema::Value as _;
            let Some(chunk_id) = doc
                .get_first(self.f_chunk)
                .and_then(|v| v.as_str())
                .map(str::to_string)
            else {
                return Err(Error::Integrity(
                    "a lexical hit has no stored chunk_id, so it cannot be cited".into(),
                ));
            };
            out.push(Candidate { chunk_id, score });
        }

        // Deterministic order: score descending, then chunk id. Tantivy's own
        // ordering among equal scores is not specified, so without this a
        // golden test could not exist.
        out.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.chunk_id.cmp(&b.chunk_id))
        });
        out.truncate(limit);
        Ok(out)
    }
}

/// Apply content demotions to a candidate list.
///
/// Separate from the search because the marker is tested against the RECORD
/// text, which the lexical index does not store: keeping the text out of the
/// index halves the artifact and keeps one copy of the truth.
pub fn apply_demotions(
    candidates: &mut [Candidate],
    plan: &LexicalPlan,
    text_of: &dyn Fn(&str) -> Option<String>,
) {
    if plan.demotions.is_empty() {
        return;
    }
    let factor = plan.factor_of();
    for c in candidates.iter_mut() {
        if let Some(text) = text_of(&c.chunk_id) {
            c.score *= factor(&text);
        }
    }
    candidates.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.chunk_id.cmp(&b.chunk_id))
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn rec(id: &str, text: &str) -> ChunkRecord {
        ChunkRecord {
            chunk_id: id.into(),
            source_id: "s".into(),
            source_path: "p.md".into(),
            node_id: None,
            ordinal: 0,
            text: text.into(),
            text_sha256: "0".repeat(64),
            metadata: Default::default(),
        }
    }

    #[test]
    fn sealing_refuses_a_batch_beyond_the_lexical_batch_limit() {
        let dir = tempfile::tempdir().unwrap();
        let mut writer = BoundedLexicalWriter::new(dir.path()).unwrap();
        // Simulate earlier commits and exercise the final pending batch.
        writer.batches = BoundedLexicalWriter::MAX_BATCHES - 1;
        assert!(!writer.add(&rec("first", "harbor")).unwrap());
        writer.commit().unwrap();
        assert_eq!(writer.batches, BoundedLexicalWriter::MAX_BATCHES);
        assert!(!writer.add(&rec("second", "lighthouse")).unwrap());
        assert!(
            matches!(writer.finish(), Err(Error::Limit(message)) if message.contains("batch limit"))
        );
    }

    fn corpus() -> Vec<ChunkRecord> {
        vec![
            rec("a", "the continental congress met in philadelphia"),
            rec("b", "washington wrote to congress about supplying the army"),
            rec(
                "c",
                "colonial newspapers reported the destruction of the tea",
            ),
        ]
    }

    fn open() -> TantivyLexicalIndex {
        TantivyLexicalIndex::open(&build(&corpus()).unwrap()).unwrap()
    }

    /// An index of 1.6.0 or earlier has no rows. Both forms give the permitted
    /// passages with the scores they have without a filter.
    #[test]
    fn a_filter_keeps_scores_and_works_on_an_index_without_rows() {
        let records = corpus();
        let dir = tempfile::tempdir().unwrap();
        let mut b = Schema::builder();
        for field in [schema().1, schema().2] {
            b.add_field(schema().0.get_field_entry(field).clone());
        }
        let index = Index::create_in_dir(dir.path(), b.build()).unwrap();
        register_tokenizer(&index);
        let mut writer: tantivy::IndexWriter =
            index.writer_with_num_threads(1, 50_000_000).unwrap();
        for r in &records {
            let mut doc = TantivyDocument::default();
            doc.add_text(schema().1, &r.chunk_id);
            doc.add_text(schema().2, &r.text);
            writer.add_document(doc).unwrap();
        }
        writer.commit().unwrap();
        writer.wait_merging_threads().unwrap();
        let old = TantivyLexicalIndex::open(&archive(dir.path()).unwrap()).unwrap();
        assert!(!old.has_rows && open().has_rows);
        let plan = LexicalPlan {
            terms: old
                .analyze("congress")
                .unwrap()
                .into_iter()
                .map(PlanTerm::user)
                .collect(),
            ..Default::default()
        };
        let mut rows = RowSet::new(records.len());
        rows.insert(1);
        rows.insert(2);
        let rows = Arc::new(rows);
        let chunk_id = |row: usize| Ok(records[row].chunk_id.clone());
        for index in [old, open()] {
            let all = index.lexical_candidates(&plan, 10).unwrap();
            assert_eq!(all.len(), 2);
            let want: Vec<_> = all.into_iter().filter(|c| c.chunk_id == "b").collect();
            let got = index
                .lexical_candidates_in(&plan, 1, Some((&rows, &chunk_id)), None)
                .unwrap();
            assert_eq!(got, want);
        }
    }

    /// A sealed artifact holds ONE segment, however many the multi-threaded
    /// writer flushed on the way. A corpus large enough to defeat any single
    /// flush proves the merge ran rather than the build getting lucky.
    #[test]
    fn a_sealed_index_holds_exactly_one_segment() {
        let many: Vec<ChunkRecord> = (0..500)
            .map(|i| {
                rec(
                    &format!("chunk-{i:04}"),
                    &format!("document number {i} discusses supply and congress at length"),
                )
            })
            .collect();
        let ix = TantivyLexicalIndex::open(&build(&many).unwrap()).unwrap();
        assert_eq!(ix.segment_count(), 1);
        assert_eq!(ix.num_docs(), 500);
    }

    /// The 2026-08-31 live-cutover defect: a corpus big enough that the
    /// writer flushes MANY segments and the default merge policy would fire
    /// background merges — which then raced the explicit force-merge and
    /// consumed its listed segment ids ("segments that were merged could not
    /// be found in the SegmentManager", every newspaper batch). With
    /// NoMergePolicy on the writer the race is structurally gone: the
    /// force-merge is the only merge, and it must still deliver one segment.
    #[test]
    fn a_large_multi_segment_build_still_seals_to_one_segment() {
        let page = "advertisement and shipping intelligence from the harbour,                     prices current, letters to the printer, acts of the assembly,                     and sundry notices of vendue "
            .repeat(20);
        let many: Vec<ChunkRecord> = (0..4_000)
            .map(|i| rec(&format!("news-{i:05}"), &format!("page {i}: {page}")))
            .collect();
        let ix = TantivyLexicalIndex::open(&build(&many).unwrap()).unwrap();
        assert_eq!(ix.segment_count(), 1);
        assert_eq!(ix.num_docs(), 4_000);
    }

    #[test]
    fn builds_opens_and_finds_by_term() {
        let ix = open();
        assert_eq!(ix.num_docs(), 3);
        let plan = LexicalPlan {
            terms: vec![PlanTerm::user("congress")],
            ..Default::default()
        };
        let hits = ix.lexical_candidates(&plan, 10).unwrap();
        let ids: Vec<&str> = hits.iter().map(|h| h.chunk_id.as_str()).collect();
        assert!(ids.contains(&"a") && ids.contains(&"b"), "{ids:?}");
        assert!(!ids.contains(&"c"));
    }

    #[test]
    fn stemming_matches_an_inflected_form() {
        let ix = open();
        // "supplying" is indexed; "supply" must find it through the stemmer.
        let plan = LexicalPlan {
            terms: vec![PlanTerm::user("suppli")],
            ..Default::default()
        };
        assert!(!ix.lexical_candidates(&plan, 10).unwrap().is_empty());
    }

    #[test]
    fn an_empty_plan_matches_nothing_without_erroring() {
        let ix = open();
        assert!(ix
            .lexical_candidates(&LexicalPlan::default(), 10)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn minimum_should_match_requires_two_terms() {
        let ix = open();
        let both = LexicalPlan {
            terms: vec![PlanTerm::user("congress"), PlanTerm::user("philadelphia")],
            minimum_should_match: 2,
            ..Default::default()
        };
        let hits = ix.lexical_candidates(&both, 10).unwrap();
        assert_eq!(hits.len(), 1, "only 'a' holds both terms");
        assert_eq!(hits[0].chunk_id, "a");
    }

    #[test]
    fn a_phrase_requires_adjacency_which_needs_positions() {
        let ix = open();
        let adjacent = LexicalPlan {
            phrases: vec![vec![
                PlanTerm::user("continent"),
                PlanTerm::user("congress"),
            ]],
            ..Default::default()
        };
        assert_eq!(ix.lexical_candidates(&adjacent, 10).unwrap().len(), 1);

        let not_adjacent = LexicalPlan {
            phrases: vec![vec![
                PlanTerm::user("congress"),
                PlanTerm::user("continent"),
            ]],
            ..Default::default()
        };
        assert!(ix.lexical_candidates(&not_adjacent, 10).unwrap().is_empty());
    }

    #[test]
    fn demotion_reorders_and_the_strongest_rule_wins() {
        let mut cands = vec![
            Candidate {
                chunk_id: "a".into(),
                score: 10.0,
            },
            Candidate {
                chunk_id: "b".into(),
                score: 9.0,
            },
        ];
        let texts: HashMap<&str, &str> = [("a", "a metadata listing"), ("b", "real content")]
            .into_iter()
            .collect();
        let plan = LexicalPlan {
            demotions: vec![
                Demotion {
                    contains: "metadata".into(),
                    multiplier: 0.5,
                },
                Demotion {
                    contains: "listing".into(),
                    multiplier: 0.1,
                },
            ],
            ..Default::default()
        };
        apply_demotions(&mut cands, &plan, &|id| {
            texts.get(id).map(|s| s.to_string())
        });
        assert_eq!(cands[0].chunk_id, "b", "the demoted hit falls below");
        // 10.0 * 0.1, not 10.0 * 0.5 * 0.1 -- the strongest wins, rules do not
        // compound into a penalty neither expressed.
        assert!((cands[1].score - 1.0).abs() < 1e-5, "{}", cands[1].score);
    }

    /// **Tantivy output is not byte-deterministic**, and this pins the fact
    /// rather than hoping otherwise.
    ///
    /// Each build names its segments with a fresh UUID, so two builds of
    /// identical records produce differently-named files and different archive
    /// bytes. The datastore design anticipated this: builds whose
    /// upstream engines emit different bytes produce different artifact ids
    /// even under the same plan, and warns against promising byte-for-byte
    /// determinism unless proven. It is now measured rather than hedged.
    ///
    /// The consequence is load-bearing: once a lexical component is in a
    /// manifest, a rebuild does NOT converge on the same artifact_id, so
    /// section 7.1 step 7's catalog convergence rule (adopt the existing row on
    /// primary-key conflict) is the mechanism that keeps a rebuild from
    /// duplicating an artifact -- not a nicety. What still converges is the
    /// LOGICAL id, which is what a session pin and an audit depend on.
    #[test]
    fn two_builds_do_not_produce_identical_bytes() {
        let a = build(&corpus()).unwrap();
        let b = build(&corpus()).unwrap();
        assert_ne!(
            a, b,
            "if Tantivy ever becomes byte-deterministic this test should fail, and the convergence story in decisions.md gets simpler -- check before 'fixing' it"
        );
        // Both still open and answer identically: non-determinism is in the
        // file NAMES and layout, not in what the index knows.
        let qa = TantivyLexicalIndex::open(&a).unwrap();
        let qb = TantivyLexicalIndex::open(&b).unwrap();
        let plan = LexicalPlan {
            terms: vec![PlanTerm::user("congress")],
            ..Default::default()
        };
        let ha: Vec<String> = qa
            .lexical_candidates(&plan, 10)
            .unwrap()
            .into_iter()
            .map(|c| c.chunk_id)
            .collect();
        let hb: Vec<String> = qb
            .lexical_candidates(&plan, 10)
            .unwrap()
            .into_iter()
            .map(|c| c.chunk_id)
            .collect();
        assert_eq!(
            ha, hb,
            "two builds must ANSWER identically even if their bytes differ"
        );
    }

    #[test]
    fn a_path_shaped_archive_entry_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let mut bad = Vec::new();
        bad.extend_from_slice(&1u32.to_le_bytes());
        let name = b"../escape";
        bad.extend_from_slice(&(name.len() as u32).to_le_bytes());
        bad.extend_from_slice(name);
        bad.extend_from_slice(&0u64.to_le_bytes());
        let err = unarchive(&bad, dir.path()).unwrap_err();
        assert!(err.to_string().contains("path-shaped"), "{err}");
    }

    #[test]
    fn a_truncated_archive_is_refused() {
        let bytes = build(&corpus()).unwrap();
        assert!(TantivyLexicalIndex::open(&bytes[..bytes.len() / 2]).is_err());
    }

    /// One entry named `a` whose declared body length is `blen`, followed by
    /// `body`.
    fn one_entry(blen: u64, body: &[u8]) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&1u32.to_le_bytes());
        bytes.extend_from_slice(&1u32.to_le_bytes());
        bytes.push(b'a');
        bytes.extend_from_slice(&blen.to_le_bytes());
        bytes.extend_from_slice(body);
        bytes
    }

    #[test]
    fn a_declared_body_length_near_u64_max_is_an_integrity_error() {
        // P15/R32: `pos + blen` overflowed on a crafted length — a panic in
        // debug builds, and in release a wrapped end that made the slice
        // `bytes[pos..end]` panic instead. The archive is read from an
        // untrusted store; a lying length is corruption, reported as such.
        for blen in [u64::MAX, u64::MAX - 16, u64::MAX / 2] {
            let dir = tempfile::tempdir().unwrap();
            let err = unarchive(&one_entry(blen, b"xyz"), dir.path()).unwrap_err();
            assert!(matches!(err, Error::Integrity(_)), "{err}");
            assert!(err.to_string().contains("body runs past the end"), "{err}");
        }
        // The same shape of lie in a name length.
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&1u32.to_le_bytes());
        bytes.extend_from_slice(&u32::MAX.to_le_bytes());
        let dir = tempfile::tempdir().unwrap();
        let err = unarchive(&bytes, dir.path()).unwrap_err();
        assert!(err.to_string().contains("name runs past the end"), "{err}");
    }

    #[test]
    fn an_exact_length_body_is_accepted_and_one_byte_short_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        unarchive(&one_entry(3, b"xyz"), dir.path()).unwrap();
        assert_eq!(std::fs::read(dir.path().join("a")).unwrap(), b"xyz");
        let dir = tempfile::tempdir().unwrap();
        let err = unarchive(&one_entry(4, b"xyz"), dir.path()).unwrap_err();
        assert!(err.to_string().contains("body runs past the end"), "{err}");
        let dir = tempfile::tempdir().unwrap();
        let err = unarchive(&[1, 0, 0], dir.path()).unwrap_err();
        assert!(err.to_string().contains("shorter than its header"), "{err}");
    }
}
