// SPDX-License-Identifier: Apache-2.0
//! Building, sealing, opening and querying one artifact.
//!
//! The seal is where identity is created, so the ordering here is load-bearing:
//! components are written and hashed first, the manifest is computed from those
//! hashes last, and `artifact_id` is the hash of the manifest. Nothing
//! attempt-specific — no timestamp, no builder, no hostname — enters the
//! manifest, which is what makes a byte-identical rebuild converge on one id
//! instead of colliding.

use sha2::{Digest, Sha256};

use crate::canonical::canonical_bytes;
use crate::documents::{
    DocumentFacts, DocumentRestriction, DocumentTable, DocumentTableBuilder, RowSet,
};
use crate::fusion::{fuse, FusedHit, FusionWeights};
use crate::model::*;
use crate::parts::{PartList, PartRef, FEATURE_BIT, PART_LIST};
use crate::records::{write_records, ChunkRecord, Records, RecordsBlob};
use crate::store::ArtifactStore;
use crate::vector::{Candidate, FileVectorIndex, FlatVectorIndex, VectorIndex};
use crate::verify::{validate_manifest, verify_component, Limits, ReaderCapabilities};
use crate::{Error, PreparedChunk};

/// Component paths. Fixed rather than configurable: a manifest names them, and
/// a second way to spell the same file is a second thing to get wrong.
pub const RECORDS_BODY: &str = "records/chunks.bin";
pub const RECORDS_INDEX: &str = "records/chunks.idx";
pub const VECTOR_DATA: &str = "vector/flat.bin";
pub const VECTOR_DISKANN_DATA: &str = "vector/diskann.bin";
pub const LEXICAL_INDEX: &str = "lexical/index.bin";
pub const DOCUMENTS: &str = "filters/documents.bin";
pub const BUILD_SPEC: &str = "build-spec.canonical.json";
pub const ARTIFACT_PLAN: &str = "artifact-plan.canonical.json";
pub const MANIFEST: &str = "manifest.json";
const EMPTY_RETENTION_PROBE: &str = "probe-records-empty-after-retention";

/// Accumulates prepared chunks, then seals them into an artifact.
pub struct ShardWriter {
    records: Vec<ChunkRecord>,
    vectors: Option<FlatVectorIndex>,
    seen: std::collections::HashSet<String>,
    documents: Option<DocumentTableBuilder>,
    parts: Option<PartList>,
}

impl ShardWriter {
    /// `dimensions` is `None` for a lexical-only corpus, which is legitimate.
    pub fn new(dimensions: Option<usize>) -> Self {
        Self {
            records: Vec::new(),
            vectors: dimensions.map(FlatVectorIndex::new),
            seen: std::collections::HashSet::new(),
            documents: None,
            parts: None,
        }
    }

    /// Seal the head of an index whose other parts are these. `passages`
    /// counts the whole index without the excluded documents. The plan must
    /// carry [`crate::parts::FEATURE_BIT`].
    pub fn with_parts(mut self, parts: Vec<PartRef>, passages: u64) -> Self {
        self.parts = Some(PartList::new(parts, passages));
        self
    }

    /// Write a table of these documents, so that a reader can apply document
    /// filters inside the artifact. It must name the document of every chunk.
    /// Call it before the first `add`.
    pub fn with_documents(mut self, documents: Vec<DocumentFacts>) -> Result<Self, Error> {
        if !self.records.is_empty() {
            return Err(Error::Invalid(
                "the documents come before the chunks".into(),
            ));
        }
        self.documents = Some(DocumentTableBuilder::new(documents)?);
        Ok(self)
    }

    /// Add one prepared chunk.
    ///
    /// Refuses a duplicate chunk id: the id is the citation target and the
    /// fusion key, so two chunks sharing one would make a citation ambiguous
    /// and let fusion silently merge different content.
    pub fn add(&mut self, chunk: PreparedChunk) -> Result<(), Error> {
        if !self.seen.insert(chunk.chunk_id.clone()) {
            return Err(Error::Invalid(format!(
                "duplicate chunk id {:?}; ids are citation targets and must be unique",
                chunk.chunk_id
            )));
        }
        match (&mut self.vectors, &chunk.embedding) {
            (Some(ix), Some(_)) if ix.dimensions() == 0 => {
                // A zero-dimension index accepts only empty embeddings and
                // serializes `dims = 0`, which `from_bytes` and
                // `validate_manifest` both refuse — so it would seal an
                // artifact no reader can open. Refused at the first chunk
                // rather than after the whole corpus has been streamed in.
                return Err(Error::Invalid(format!(
                    "chunk {:?}: this shard declares a zero-dimension vector index, which \
                     no reader can open; a lexical-only shard declares no dimensions",
                    chunk.chunk_id
                )));
            }
            (Some(ix), Some(e)) => ix.push(&chunk.chunk_id, e)?,
            (Some(_), None) => {
                return Err(Error::Invalid(format!(
                    "chunk {:?} has no embedding but this shard declares vectors; a partial \
                     vector leg would rank some chunks and silently exclude others",
                    chunk.chunk_id
                )))
            }
            (None, Some(_)) => {
                return Err(Error::Invalid(format!(
                    "chunk {:?} carries an embedding but this shard declares none",
                    chunk.chunk_id
                )))
            }
            (None, None) => {}
        }
        if let Some(documents) = &mut self.documents {
            documents.add(&chunk.source_id)?;
        }
        self.records.push(ChunkRecord {
            chunk_id: chunk.chunk_id,
            source_id: chunk.source_id,
            source_path: chunk.source_path,
            node_id: chunk.node_id,
            ordinal: chunk.ordinal,
            text: chunk.text,
            text_sha256: hex::encode(chunk.text_sha256),
            metadata: chunk.metadata,
        });
        Ok(())
    }

    pub fn len(&self) -> usize {
        self.records.len()
    }

    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    /// Write every component, then compute the manifest from what was written.
    ///
    /// Returns the manifest and its `artifact_id`. The manifest is NOT written
    /// here: publication writes it last, after the components are durable, so a
    /// visible manifest always describes components that exist (§7.1 step 9).
    pub fn seal(
        self,
        spec: &BuildSpec,
        plan: &ArtifactBuildPlan,
        store: &dyn ArtifactStore,
    ) -> Result<SealedArtifact, Error> {
        let first_id = self.records.iter().map(|r| r.chunk_id.as_str()).min();
        let intentionally_empty = spec.scope.kind == ScopeKind::Collection
            && spec.sources.is_empty()
            && spec.embedder.is_none()
            && self.vectors.is_none()
            && matches!(spec.extractor.config.get(RETENTION_EXCLUSIONS_SHA256),
                Some(Param::Text(digest)) if digest.len() == 64
                    && digest.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
        if first_id.is_none() && !intentionally_empty {
            return Err(Error::Invalid(
                "refusing to seal an artifact with no chunks; an empty index answers every \
                 query with nothing and looks identical to a broken one"
                    .into(),
            ));
        }

        let heads = plan
            .envelope
            .feature_bits
            .iter()
            .any(|bit| bit == FEATURE_BIT);
        if heads != self.parts.is_some() {
            return Err(Error::Invalid(
                "the plan and the writer disagree about other parts".into(),
            ));
        }

        let mut components = Vec::new();
        let mut put = |path: &str, purpose: ComponentPurpose, bytes: &[u8], required: bool| {
            store.put_component(path, bytes)?;
            components.push(Component {
                path: path.to_string(),
                purpose,
                bytes_len: bytes.len() as u64,
                sha256: hex::encode(Sha256::digest(bytes)),
                required,
            });
            Ok::<(), Error>(())
        };

        // The canonical sidecars, so an artifact carries the documents whose
        // hashes name it and can be audited without the catalog.
        let spec_bytes = canonical_bytes(spec)?;
        let plan_bytes = canonical_bytes(plan)?;
        put(
            BUILD_SPEC,
            ComponentPurpose::ManifestSidecar,
            &spec_bytes,
            true,
        )?;
        put(
            ARTIFACT_PLAN,
            ComponentPurpose::ManifestSidecar,
            &plan_bytes,
            true,
        )?;

        let RecordsBlob { body, index } = write_records(&self.records)?;
        put(RECORDS_BODY, ComponentPurpose::Records, &body, true)?;
        put(RECORDS_INDEX, ComponentPurpose::Records, &index, true)?;

        // The lexical index. Written here rather than left implied: a manifest
        // that names a lexical engine while carrying no lexical files describes
        // an artifact that cannot answer a lexical query, and every checksum
        // would still pass. A build without the engine refuses here; see
        // `lexical_component`.
        let lexical = lexical_component(&self.records, plan)?;
        put(LEXICAL_INDEX, ComponentPurpose::Lexical, &lexical, true)?;
        if let Some(documents) = self.documents {
            let bytes = documents.finish().to_bytes();
            put(DOCUMENTS, ComponentPurpose::Filters, &bytes, false)?;
        }
        if let Some(list) = &self.parts {
            let bytes = crate::parts::to_bytes(list)?;
            put(PART_LIST, ComponentPurpose::ManifestSidecar, &bytes, true)?;
        }

        let mut engines = vec![EngineRef {
            role: EngineRole::Records,
            engine_id: "munarium-records".into(),
            engine_revision: "0.1.0".into(),
        }];
        // The vector leg. The PLAN names the engine and the seal materializes
        // exactly that engine (§6.3: the plan records physical decisions; the
        // seal is where corpus size is finally known, so the plan was built
        // with the count in hand). Every disagreement between the staged
        // chunks and the plan is a refusal, because the alternatives are an
        // artifact that lies about its own engine or one with a half-present
        // leg.
        let (vectors, dimensions) = match (&self.vectors, &plan.vector) {
            (None, None) => (None, None),
            (None, Some(v)) => {
                return Err(Error::Invalid(format!(
                    "the plan names vector engine {:?} but no chunk carried an embedding",
                    v.engine_id
                )));
            }
            (Some(_), None) => {
                return Err(Error::Invalid(
                    "chunks carried embeddings but the plan names no vector engine".into(),
                ));
            }
            (Some(ix), Some(v)) => {
                match (v.engine_id.as_str(), v.kind) {
                    ("munarium-flat", crate::model::VectorKind::Exact) => {
                        let bytes = ix.to_bytes()?;
                        put(VECTOR_DATA, ComponentPurpose::Vector, &bytes, false)?;
                    }
                    ("diskann", crate::model::VectorKind::Approximate) => {
                        #[cfg(feature = "vector-diskann")]
                        {
                            let params = crate::vector_diskann::GraphParams::from_plan_map(
                                v.graph.as_ref().ok_or_else(|| {
                                    Error::Invalid(
                                        "a diskann plan must carry its graph parameters".into(),
                                    )
                                })?,
                            )?;
                            let entries: Vec<(String, Vec<f32>)> = ix
                                .entries()
                                .map(|(id, e)| (id.to_string(), e.to_vec()))
                                .collect();
                            let graph = crate::vector_diskann::DiskAnnVectorIndex::build(
                                ix.dimensions(),
                                &entries,
                                params,
                            )?;
                            let bytes = graph.to_bytes()?;
                            put(VECTOR_DISKANN_DATA, ComponentPurpose::Vector, &bytes, false)?;
                        }
                        #[cfg(not(feature = "vector-diskann"))]
                        {
                            return Err(Error::Unsupported(
                                "the plan names the diskann engine but this build has no \
                                 approximate vector engine compiled in; sealing would produce \
                                 an artifact that claims an engine it does not carry"
                                    .into(),
                            ));
                        }
                    }
                    (engine, kind) => {
                        return Err(Error::Invalid(format!(
                            "unknown vector engine/kind combination {engine:?}/{kind:?}; \
                             approved engines are munarium-flat (exact) and diskann \
                             (approximate)"
                        )));
                    }
                }
                engines.push(EngineRef {
                    role: EngineRole::Vector,
                    engine_id: v.engine_id.clone(),
                    engine_revision: v.engine_revision.clone(),
                });
                (Some(ix.len() as u64), Some(ix.dimensions() as u32))
            }
        };
        engines.push(EngineRef {
            role: EngineRole::Lexical,
            engine_id: plan.lexical.engine_id.clone(),
            engine_revision: plan.lexical.engine_revision.clone(),
        });

        let documents = {
            let mut ids: Vec<&str> = self.records.iter().map(|r| r.source_id.as_str()).collect();
            ids.sort_unstable();
            ids.dedup();
            ids.len() as u64
        };

        // A probe over the artifact's own content: the first record, by id.
        // It proves the index ANSWERS, which a checksum cannot -- a correctly
        // transferred but wrongly built index passes every checksum.
        finish_seal(
            plan,
            &spec_bytes,
            &plan_bytes,
            engines,
            components,
            Counts {
                chunks: self.records.len() as u64,
                documents,
                terms: self.records.len() as u64,
                vectors,
                dimensions,
            },
            first_id.map(str::to_owned),
        )
    }
}

fn finish_seal(
    plan: &ArtifactBuildPlan,
    spec_bytes: &[u8],
    plan_bytes: &[u8],
    mut engines: Vec<EngineRef>,
    mut components: Vec<Component>,
    counts: Counts,
    first_id: Option<String>,
) -> Result<SealedArtifact, Error> {
    // Sorted so the manifest is a function of content, not of the order
    // this function happened to push in.
    engines.sort_by(|a, b| {
        a.role
            .cmp(&b.role)
            .then_with(|| a.engine_id.cmp(&b.engine_id))
    });
    components.sort_by(|a, b| a.path.cmp(&b.path));
    let probes = vec![Probe {
        id: match first_id {
            Some(_) => "probe-record-first",
            None => EMPTY_RETENTION_PROBE,
        }
        .into(),
        kind: ProbeKind::Record,
        query: None,
        expect: ProbeExpectation {
            chunk_ids: first_id.into_iter().collect(),
            result_sha256: None,
        },
    }];

    let manifest = ArtifactManifest {
        manifest_version: 1,
        format_version: plan.envelope.format_version,
        build_spec_sha256: hex::encode(Sha256::digest(spec_bytes)),
        artifact_plan_sha256: hex::encode(Sha256::digest(plan_bytes)),
        engines,
        components,
        range_map: None,
        counts,
        reader: ReaderRange {
            min_version: 1,
            max_version: plan.envelope.format_version,
            required_features: plan.envelope.feature_bits.clone(),
        },
        probes,
    };
    let artifact_id = manifest.artifact_id()?;
    Ok(SealedArtifact {
        manifest,
        artifact_id,
    })
}

#[cfg(feature = "lexical-tantivy")]
mod bounded {
    use std::collections::HashSet;
    use std::fs::{self, File};
    use std::io::{self, BufWriter, Read, Seek, Write};
    use std::path::Path;
    #[cfg(test)]
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };

    use super::*;
    use crate::lexical::{write_archive, BoundedLexicalWriter};
    use crate::store::LocalFileStore;

    const RECORD_BYTES: usize = 4 * 1024 * 1024;
    const ID_BYTES: usize = 32 * 1024 * 1024;
    const BUFFER_BYTES: usize = 64 * 1024;

    struct ByteLimit<W> {
        writer: W,
        remaining: u64,
    }

    #[derive(Debug, thiserror::Error)]
    #[error("bounded shard byte budget exhausted")]
    struct ByteBudgetExceeded;

    fn classify_byte_limit(error: Error, budget: &str) -> Error {
        match &error {
            Error::Io(e)
                if e.get_ref()
                    .is_some_and(|cause| cause.is::<ByteBudgetExceeded>()) =>
            {
                Error::Limit(format!("bounded {budget} byte budget exhausted"))
            }
            _ => error,
        }
    }

    impl<W: Write> Write for ByteLimit<W> {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if buf.len() as u64 > self.remaining {
                return Err(io::Error::other(ByteBudgetExceeded));
            }
            let bytes = self.writer.write(buf)?;
            self.remaining -= bytes as u64;
            Ok(bytes)
        }

        fn flush(&mut self) -> io::Result<()> {
            self.writer.flush()
        }
    }

    fn write_bounded_archive(dir: &Path, archive: &mut ByteLimit<impl Write>) -> Result<(), Error> {
        write_archive(dir, &mut *archive)
            .and_then(|()| archive.flush().map_err(Error::Io))
            .map_err(|e| classify_byte_limit(e, "lexical archive"))
    }

    fn bounded_record_frame(record: &ChunkRecord) -> Result<Vec<u8>, Error> {
        let mut frame = ByteLimit {
            writer: Vec::new(),
            remaining: RECORD_BYTES as u64,
        };
        serde_json::to_writer(&mut frame, record)
            .map_err(|e| Error::Limit(format!("cannot stage bounded shard record: {e}")))?;
        frame
            .write_all(b"\n")
            .map_err(|e| classify_byte_limit(e.into(), "shard record"))?;
        Ok(frame.writer)
    }

    struct FlatFiles {
        dimensions: usize,
        ids: BufWriter<File>,
        values: BufWriter<File>,
    }

    /// A file-backed shard writer for lexical and exact-vector artifacts.
    ///
    /// Scratch files are owned by this writer and removed on drop. Supply a
    /// fresh, private staging store. The writer never publishes a manifest.
    /// After any `add` error the writer refuses to seal.
    pub struct BoundedShardWriter {
        body: BufWriter<File>,
        index: BufWriter<File>,
        flat: Option<FlatFiles>,
        lexical: BoundedLexicalWriter,
        chunks: HashSet<Box<str>>,
        sources: HashSet<Box<str>>,
        documents: Option<DocumentTableBuilder>,
        id_bytes: usize,
        body_bytes: u64,
        staged_bytes: u64,
        lexical_bytes: u64,
        byte_limit: u64,
        failed: bool,
        // Open files and the lexical worker must drop before the scratch dir.
        scratch: tempfile::TempDir,
        staging: LocalFileStore,
        #[cfg(test)]
        peak_buffers: Arc<AtomicUsize>,
    }

    impl ShardWriter {
        /// Start a bounded, disk-backed build with an explicit staging byte
        /// budget. Only the ordinary writer supports an approximate graph.
        pub fn bounded(
            dimensions: Option<usize>,
            staging: LocalFileStore,
            byte_limit: u64,
        ) -> Result<BoundedShardWriter, Error> {
            BoundedShardWriter::new(dimensions, staging, byte_limit)
        }
    }

    impl BoundedShardWriter {
        fn new(
            dimensions: Option<usize>,
            staging: LocalFileStore,
            byte_limit: u64,
        ) -> Result<Self, Error> {
            if dimensions.is_some_and(|n| n == 0 || u32::try_from(n).is_err()) {
                return Err(Error::Invalid("invalid flat vector dimensions".into()));
            }
            let scratch = tempfile::tempdir_in(staging.root())?;
            let path = scratch.path();
            for dir in ["records", "lexical", "vector", "filters", "tantivy"] {
                fs::create_dir(path.join(dir))?;
            }
            let create = |name| -> Result<BufWriter<File>, Error> {
                Ok(BufWriter::with_capacity(
                    BUFFER_BYTES,
                    File::create_new(path.join(name))?,
                ))
            };
            let flat = if let Some(dimensions) = dimensions {
                let mut ids = create(VECTOR_DATA)?;
                ids.write_all(&(dimensions as u64).to_le_bytes())?;
                ids.write_all(&0u64.to_le_bytes())?;
                Some(FlatFiles {
                    dimensions,
                    ids,
                    values: create("vector-values")?,
                })
            } else {
                None
            };
            let lexical = BoundedLexicalWriter::new(&path.join("tantivy"))?;
            let initial = Self {
                body: create(RECORDS_BODY)?,
                index: create(RECORDS_INDEX)?,
                staged_bytes: if flat.is_some() { 16 } else { 0 },
                flat,
                lexical,
                lexical_bytes: directory_bytes(&path.join("tantivy"))?,
                chunks: HashSet::new(),
                sources: HashSet::new(),
                documents: None,
                id_bytes: 0,
                body_bytes: 0,
                byte_limit,
                failed: false,
                scratch,
                staging,
                #[cfg(test)]
                peak_buffers: Arc::default(),
            };
            initial.room(0)?;
            Ok(initial)
        }

        /// As [`ShardWriter::with_documents`].
        pub fn with_documents(mut self, documents: Vec<DocumentFacts>) -> Result<Self, Error> {
            if !self.chunks.is_empty() {
                return Err(Error::Invalid(
                    "the documents come before the chunks".into(),
                ));
            }
            self.documents = Some(DocumentTableBuilder::new(documents)?);
            Ok(self)
        }

        /// Consume one record and its embedding. At most one serialized record
        /// is held alongside the lexical queue and file buffers.
        pub fn add(&mut self, chunk: PreparedChunk) -> Result<(), Error> {
            if self.failed {
                return Err(Error::Invalid("bounded shard writer already failed".into()));
            }
            let result = self.add_record(chunk);
            self.failed = result.is_err();
            result
        }

        fn add_record(&mut self, chunk: PreparedChunk) -> Result<(), Error> {
            let values = match (&self.flat, chunk.embedding) {
                (Some(flat), Some(values))
                    if values.len() == flat.dimensions && values.iter().all(|v| v.is_finite()) =>
                {
                    Some(values)
                }
                (None, None) => None,
                _ => {
                    return Err(Error::Invalid(
                        "chunk embedding disagrees with shard".into(),
                    ))
                }
            };
            if self.chunks.contains(chunk.chunk_id.as_str()) {
                return Err(Error::Invalid("duplicate chunk id in bounded shard".into()));
            }
            let record = ChunkRecord {
                chunk_id: chunk.chunk_id,
                source_id: chunk.source_id,
                source_path: chunk.source_path,
                node_id: chunk.node_id,
                ordinal: chunk.ordinal,
                text: chunk.text,
                text_sha256: hex::encode(chunk.text_sha256),
                metadata: chunk.metadata,
            };
            let frame = bounded_record_frame(&record)?;
            #[cfg(test)]
            let record_bytes = frame.capacity() + record.text.capacity();
            #[cfg(test)]
            self.note_buffers(record_bytes);
            // Charge a slot as well as its string contents, including room for
            // hash table growth. A million tiny ids cannot escape the budget.
            let new_source = !self.sources.contains(record.source_id.as_str());
            let id_bytes = 96
                + record.chunk_id.len()
                + if new_source {
                    96 + record.source_id.len()
                } else {
                    0
                };
            if self.id_bytes + id_bytes > ID_BYTES {
                return Err(Error::Limit("bounded shard id budget exhausted".into()));
            }
            let vector_bytes = values.as_ref().map_or(0, |v| {
                // Values briefly occupy both the tail and the final component.
                4 + record.chunk_id.len() as u64 + 8 * v.len() as u64
            });
            let bytes = 8 + frame.len() as u64 + vector_bytes;
            self.room(bytes)?;
            if self.lexical.add(&record)? {
                self.lexical_bytes = directory_bytes(&self.scratch.path().join("tantivy"))?;
                self.room(bytes)?;
            }
            #[cfg(test)]
            self.note_buffers(record_bytes + id_bytes);
            self.index.write_all(&self.body_bytes.to_le_bytes())?;
            self.body.write_all(&frame)?;
            if let (Some(flat), Some(values)) = (&mut self.flat, values) {
                flat.ids
                    .write_all(&(record.chunk_id.len() as u32).to_le_bytes())?;
                flat.ids.write_all(record.chunk_id.as_bytes())?;
                for v in values {
                    flat.values.write_all(&v.to_le_bytes())?;
                }
            }
            if let Some(documents) = &mut self.documents {
                documents.add(&record.source_id)?;
            }
            self.body_bytes += frame.len() as u64;
            self.staged_bytes += bytes;
            self.id_bytes += id_bytes;
            self.chunks.insert(record.chunk_id.into_boxed_str());
            if new_source {
                self.sources.insert(record.source_id.into_boxed_str());
            }
            Ok(())
        }

        fn room(&self, bytes: u64) -> Result<u64, Error> {
            self.byte_limit
                .checked_sub(self.staged_bytes)
                .and_then(|n| n.checked_sub(self.lexical_bytes))
                .and_then(|n| n.checked_sub(bytes))
                .ok_or_else(|| Error::Limit("bounded shard staging byte budget exhausted".into()))
        }

        #[cfg(test)]
        fn file_buffer_bytes(&self) -> usize {
            self.body.capacity()
                + self.index.capacity()
                + self
                    .flat
                    .as_ref()
                    .map_or(0, |flat| flat.ids.capacity() + flat.values.capacity())
        }

        #[cfg(test)]
        fn note_buffers(&self, extra: usize) {
            self.peak_buffers.fetch_max(
                self.file_buffer_bytes() + self.id_bytes + self.lexical.queued_bytes() + extra,
                Ordering::Relaxed,
            );
        }

        /// Seal the component files into the staging store. The output uses
        /// the same v1 records, flat vectors and lexical archive formats.
        pub fn seal(
            mut self,
            spec: &BuildSpec,
            plan: &ArtifactBuildPlan,
        ) -> Result<SealedArtifact, Error> {
            let first_id = self
                .chunks
                .iter()
                .min()
                .filter(|_| !self.failed)
                .ok_or_else(|| {
                    Error::Invalid("cannot seal a failed or empty bounded shard".into())
                })?
                .to_string();
            match (&self.flat, &plan.vector) {
                (None, None) => {}
                (Some(_), Some(v))
                    if v.engine_id == "munarium-flat" && v.kind == VectorKind::Exact => {}
                _ => {
                    return Err(Error::Unsupported(
                        "bounded seal requires a matching exact or lexical-only plan".into(),
                    ))
                }
            }
            if plan
                .envelope
                .feature_bits
                .iter()
                .any(|bit| bit == FEATURE_BIT)
            {
                return Err(Error::Unsupported(
                    "bounded seal holds the whole index version".into(),
                ));
            }
            let chunks = self.chunks.len() as u64;
            let documents = self.sources.len() as u64;
            // Release the admission tables before finishing the engines.
            drop(std::mem::take(&mut self.chunks));
            drop(std::mem::take(&mut self.sources));
            let spec_bytes = canonical_bytes(spec)?;
            let plan_bytes = canonical_bytes(plan)?;
            #[cfg(test)]
            let resident = self.file_buffer_bytes() + spec_bytes.capacity() + plan_bytes.capacity();
            #[cfg(test)]
            self.peak_buffers
                .fetch_max(resident + self.lexical.queued_bytes(), Ordering::Relaxed);
            let sidecar_bytes = (spec_bytes.len() + plan_bytes.len()) as u64;
            self.room(sidecar_bytes)?;
            self.staged_bytes += sidecar_bytes;
            let documents_bytes = self.documents.take().map(|d| d.finish().to_bytes());
            if let Some(bytes) = &documents_bytes {
                self.room(bytes.len() as u64)?;
                self.staged_bytes += bytes.len() as u64;
                fs::write(self.scratch.path().join(DOCUMENTS), bytes)?;
            }
            let scratch = self.scratch.path();
            let lexical = scratch.join("tantivy");
            let segments = self.lexical.finish()?;
            if plan
                .lexical
                .segments
                .is_some_and(|expected| expected as usize != segments)
            {
                return Err(Error::Invalid(
                    "bounded lexical index disagrees with the plan's segment count".into(),
                ));
            }
            let lexical_bytes = directory_bytes(&lexical)?;
            let remaining = self
                .byte_limit
                .checked_sub(self.staged_bytes)
                .and_then(|n| n.checked_sub(lexical_bytes))
                .ok_or_else(|| {
                    Error::Limit("bounded shard staging byte budget exhausted".into())
                })?;
            fs::write(scratch.join(BUILD_SPEC), &spec_bytes)?;
            fs::write(scratch.join(ARTIFACT_PLAN), &plan_bytes)?;
            let mut archive = ByteLimit {
                writer: BufWriter::with_capacity(
                    BUFFER_BYTES,
                    File::create_new(scratch.join(LEXICAL_INDEX))?,
                ),
                remaining,
            };
            #[cfg(test)]
            self.peak_buffers
                .fetch_max(resident + archive.writer.capacity(), Ordering::Relaxed);
            write_bounded_archive(&lexical, &mut archive)?;
            drop(archive);
            fs::remove_dir_all(lexical)?;
            self.body.flush()?;
            self.index.flush()?;
            drop((self.body, self.index));

            let mut files = vec![
                (BUILD_SPEC, ComponentPurpose::ManifestSidecar, true),
                (ARTIFACT_PLAN, ComponentPurpose::ManifestSidecar, true),
                (RECORDS_BODY, ComponentPurpose::Records, true),
                (RECORDS_INDEX, ComponentPurpose::Records, true),
                (LEXICAL_INDEX, ComponentPurpose::Lexical, true),
            ];
            if documents_bytes.is_some() {
                files.push((DOCUMENTS, ComponentPurpose::Filters, false));
            }
            let mut engines = vec![
                EngineRef {
                    role: EngineRole::Records,
                    engine_id: "munarium-records".into(),
                    engine_revision: "0.1.0".into(),
                },
                EngineRef {
                    role: EngineRole::Lexical,
                    engine_id: plan.lexical.engine_id.clone(),
                    engine_revision: plan.lexical.engine_revision.clone(),
                },
            ];
            let mut dimensions = None;
            if let (Some(mut flat), Some(vector)) = (self.flat, &plan.vector) {
                flat.values.flush()?;
                drop(flat.values);
                let values = scratch.join("vector-values");
                io::copy(&mut File::open(&values)?, &mut flat.ids)?;
                flat.ids.seek(io::SeekFrom::Start(8))?;
                flat.ids.write_all(&chunks.to_le_bytes())?;
                flat.ids.flush()?;
                drop(flat.ids);
                fs::remove_file(values)?;
                dimensions = Some(flat.dimensions as u32);
                files.push((VECTOR_DATA, ComponentPurpose::Vector, false));
                engines.push(EngineRef {
                    role: EngineRole::Vector,
                    engine_id: vector.engine_id.clone(),
                    engine_revision: vector.engine_revision.clone(),
                });
            }
            let mut components = Vec::new();
            let mut block = vec![0; BUFFER_BYTES];
            #[cfg(test)]
            self.peak_buffers.fetch_max(
                spec_bytes.capacity() + plan_bytes.capacity() + block.capacity(),
                Ordering::Relaxed,
            );
            for (path, purpose, required) in files {
                let mut file = File::open(scratch.join(path))?;
                let mut hash = Sha256::new();
                let mut bytes_len = 0;
                loop {
                    let n = file.read(&mut block)?;
                    if n == 0 {
                        break;
                    }
                    hash.update(&block[..n]);
                    bytes_len += n as u64;
                }
                components.push(Component {
                    path: path.into(),
                    purpose,
                    bytes_len,
                    sha256: hex::encode(hash.finalize()),
                    required,
                });
            }
            let sealed = finish_seal(
                plan,
                &spec_bytes,
                &plan_bytes,
                engines,
                components,
                Counts {
                    chunks,
                    documents,
                    terms: chunks,
                    vectors: dimensions.map(|_| chunks),
                    dimensions,
                },
                Some(first_id),
            )?;
            // Publication writes this canonical manifest after the components.
            // The lexical archive no longer overlaps the Tantivy scratch here.
            let manifest_bytes = sealed.manifest_bytes()?.len() as u64;
            let components: u64 = sealed.manifest.components.iter().map(|c| c.bytes_len).sum();
            let spare_bytes = self.byte_limit.saturating_sub(components);
            if manifest_bytes > spare_bytes {
                return Err(Error::Limit(
                    "bounded shard manifest exceeds staging byte budget".into(),
                ));
            }
            let mut moved = Vec::new();
            for component in &sealed.manifest.components {
                let target = self.staging.root().join(&component.path);
                let result = stage_component(
                    &scratch.join(&component.path),
                    &target,
                    component.bytes_len,
                    spare_bytes,
                    |source, target| fs::hard_link(source, target),
                );
                if let Err(error) = result {
                    for path in moved {
                        let _ = fs::remove_file(path);
                    }
                    return Err(error);
                }
                moved.push(target);
            }
            Ok(sealed)
        }
    }

    fn stage_component(
        source: &Path,
        target: &Path,
        bytes: u64,
        spare_bytes: u64,
        link: impl FnOnce(&Path, &Path) -> io::Result<()>,
    ) -> Result<(), Error> {
        let parent = target
            .parent()
            .ok_or_else(|| Error::Path("staged component has no parent".into()))?;
        fs::create_dir_all(parent)?;
        // Rust leaves the Win32 ERROR_NOT_SUPPORTED code uncategorized.
        const ERROR_NOT_SUPPORTED: i32 = 50;
        match link(source, target) {
            Ok(()) => return Ok(()),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::Unsupported | io::ErrorKind::CrossesDevices
                ) || (cfg!(windows) && e.raw_os_error() == Some(ERROR_NOT_SUPPORTED)) => {}
            Err(e) => return Err(e.into()),
        }
        if bytes > spare_bytes {
            return Err(Error::Limit(
                "bounded shard component copy exceeds staging byte budget".into(),
            ));
        }
        let mut source_file = File::open(source)?;
        let mut target_file = File::create_new(target)?;
        let copied = io::copy(&mut (&mut source_file).take(bytes), &mut target_file);
        drop((source_file, target_file));
        let result = copied.and_then(|n| {
            if n != bytes {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "staged component is truncated",
                ));
            }
            fs::remove_file(source)
        });
        if let Err(e) = result {
            let _ = fs::remove_file(target);
            return Err(e.into());
        }
        Ok(())
    }

    fn directory_bytes(path: &std::path::Path) -> Result<u64, Error> {
        let mut bytes = 0;
        for entry in fs::read_dir(path)? {
            bytes += entry?.metadata()?.len();
        }
        Ok(bytes)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn record_budget_counts_the_newline_at_four_mib() {
            let mut record = ChunkRecord {
                chunk_id: "c".into(),
                source_id: "s".into(),
                source_path: "notes.txt".into(),
                node_id: None,
                ordinal: 0,
                text: String::new(),
                text_sha256: "0".repeat(64),
                metadata: Default::default(),
            };
            let body_overhead = serde_json::to_vec(&record).unwrap().len();
            record.text = "x".repeat(RECORD_BYTES - body_overhead - 1);
            assert_eq!(bounded_record_frame(&record).unwrap().len(), RECORD_BYTES);
            record.text.push('x');
            assert_eq!(serde_json::to_vec(&record).unwrap().len(), RECORD_BYTES);
            assert!(
                matches!(bounded_record_frame(&record), Err(Error::Limit(message))
                if message.contains("shard record byte budget"))
            );
        }

        #[test]
        fn lexical_archive_reports_budget_exhaustion_as_limit() {
            let dir = tempfile::tempdir().unwrap();
            fs::write(dir.path().join("meta.json"), b"fictional archive content").unwrap();
            let mut expected = Vec::new();
            write_archive(dir.path(), &mut expected).unwrap();
            let mut bounded = ByteLimit {
                writer: Vec::new(),
                remaining: expected.len() as u64 - 1,
            };
            assert!(matches!(write_bounded_archive(dir.path(), &mut bounded),
                Err(Error::Limit(message)) if message.contains("lexical archive byte budget")));
            let mut exact = ByteLimit {
                writer: Vec::new(),
                remaining: expected.len() as u64,
            };
            write_bounded_archive(dir.path(), &mut exact).unwrap();
            assert_eq!(exact.writer, expected);
        }

        #[test]
        fn an_unsupported_hard_link_uses_a_quota_checked_copy() {
            let dir = tempfile::tempdir().unwrap();
            let source = dir.path().join("source");
            let target = dir.path().join("target");
            let bytes = b"fictional component";
            fs::write(&source, bytes).unwrap();
            let unsupported = |_: &Path, _: &Path| Err(io::ErrorKind::Unsupported.into());
            assert!(matches!(
                stage_component(&source, &target, bytes.len() as u64, 0, unsupported),
                Err(Error::Limit(_))
            ));
            assert!(!target.exists());
            stage_component(
                &source,
                &target,
                bytes.len() as u64,
                bytes.len() as u64,
                unsupported,
            )
            .unwrap();
            assert_eq!(fs::read(&target).unwrap(), bytes);
            assert!(
                !source.exists(),
                "the temporary copy is charged only until the move finishes"
            );
        }

        #[test]
        fn a_denied_hard_link_does_not_copy_the_component() {
            let dir = tempfile::tempdir().unwrap();
            let source = dir.path().join("source");
            let target = dir.path().join("target");
            let bytes = b"fictional component";
            fs::write(&source, bytes).unwrap();
            let result = stage_component(&source, &target, bytes.len() as u64, u64::MAX, |_, _| {
                Err(io::ErrorKind::PermissionDenied.into())
            });
            assert!(
                matches!(result, Err(Error::Io(e)) if e.kind() == io::ErrorKind::PermissionDenied)
            );
            assert_eq!(fs::read(&source).unwrap(), bytes);
            assert!(!target.exists());
        }

        #[cfg(windows)]
        #[test]
        fn a_windows_not_supported_error_uses_the_copy_fallback() {
            let dir = tempfile::tempdir().unwrap();
            let source = dir.path().join("source");
            let target = dir.path().join("target");
            let bytes = b"fictional component";
            fs::write(&source, bytes).unwrap();
            stage_component(
                &source,
                &target,
                bytes.len() as u64,
                bytes.len() as u64,
                |_, _| Err(io::Error::from_raw_os_error(50)),
            )
            .unwrap();
            assert_eq!(fs::read(&target).unwrap(), bytes);
            assert!(!source.exists());
        }

        #[test]
        fn adding_a_chunk_that_exceeds_the_id_budget_is_refused() {
            let dir = tempfile::tempdir().unwrap();
            let store = LocalFileStore::new(dir.path()).unwrap();
            let mut writer = ShardWriter::bounded(None, store, 1024 * 1024).unwrap();
            // Seed the existing charge to exercise admission at the production
            // limit without having to retain 32 MiB of fixture ids.
            let chunk_charge = 96 + "chunk".len() + 96 + "source".len();
            writer.id_bytes = ID_BYTES - chunk_charge + 1;
            let result = writer.add(PreparedChunk {
                chunk_id: "chunk".into(),
                source_id: "source".into(),
                source_path: "notes.txt".into(),
                node_id: None,
                ordinal: 0,
                text: "harbor".into(),
                text_sha256: Sha256::digest(b"harbor").into(),
                embedding: None,
                metadata: Default::default(),
            });
            assert!(matches!(result, Err(Error::Limit(message)) if message.contains("id budget")));
            assert!(writer.chunks.is_empty());
            assert_eq!(writer.lexical.queued_bytes(), 0);
        }

        #[test]
        fn large_seal_keeps_record_and_component_buffers_bounded() {
            let dir = tempfile::tempdir().unwrap();
            let store = LocalFileStore::new(dir.path()).unwrap();
            let mut writer =
                ShardWriter::bounded(Some(3), store.clone(), 128 * 1024 * 1024).unwrap();
            // More than 20 MiB of text in batches that exercise real lexical
            // commits, including real postings for a repeated indexed term.
            let text = "harbor  ".repeat(16_384);
            let total = 160;
            for n in 0..total {
                writer
                    .add(PreparedChunk {
                        chunk_id: format!("c-{n:03}"),
                        source_id: "s".into(),
                        source_path: "notes.txt".into(),
                        node_id: None,
                        ordinal: n,
                        text_sha256: Sha256::digest(text.as_bytes()).into(),
                        text: text.clone(),
                        embedding: Some(vec![1.0, -0.0, 0.5]),
                        metadata: Default::default(),
                    })
                    .unwrap();
                if n == 0 {
                    // Test the accounting itself as well as the peak ceiling.
                    let during_add = writer.peak_buffers.swap(0, Ordering::Relaxed);
                    writer.note_buffers(0);
                    assert!(writer.id_bytes > 0);
                    assert!(writer.lexical.queued_bytes() > 0);
                    assert_eq!(
                        writer.peak_buffers.load(Ordering::Relaxed),
                        writer.file_buffer_bytes()
                            + writer.id_bytes
                            + writer.lexical.queued_bytes()
                    );
                    writer.peak_buffers.fetch_max(during_add, Ordering::Relaxed);
                }
            }
            let peak_buffers = Arc::clone(&writer.peak_buffers);
            assert!(writer.body_bytes > 20 * 1024 * 1024);
            assert!(writer.lexical_bytes > 0);
            let spec = serde_json::from_str(include_str!(
                "../../../contract/datastore/examples/build-spec.collection.json"
            ))
            .unwrap();
            let mut plan: ArtifactBuildPlan = serde_json::from_str(include_str!(
                "../../../contract/datastore/examples/artifact-plan.tantivy-exact.json"
            ))
            .unwrap();
            plan.lexical.segments = None;
            let sealed = writer.seal(&spec, &plan).unwrap();
            let peak = peak_buffers.load(Ordering::Relaxed);
            assert!(
                (4 * 1024 * 1024..=5 * 1024 * 1024).contains(&peak),
                "{peak}"
            );
            assert_eq!(sealed.manifest.counts.chunks, u64::from(total));
            assert_eq!(sealed.manifest.counts.documents, 1);
            assert!(store.head_component(RECORDS_BODY).unwrap() > 20 * 1024 * 1024);
            assert!(!store.exists(MANIFEST).unwrap());
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 5);
        }
    }
}

#[cfg(feature = "lexical-tantivy")]
pub use bounded::BoundedShardWriter;

/// What a seal produced: the manifest and the id it hashes to.
#[derive(Debug, Clone)]
pub struct SealedArtifact {
    pub manifest: ArtifactManifest,
    pub artifact_id: String,
}

impl SealedArtifact {
    /// Canonical manifest bytes — what publication writes last and what a
    /// reader hashes to check the id.
    pub fn manifest_bytes(&self) -> Result<Vec<u8>, Error> {
        canonical_bytes(&self.manifest)
    }

    /// Write the manifest, completing publication.
    pub fn publish_manifest(&self, store: &dyn ArtifactStore) -> Result<(), Error> {
        store.put_component(MANIFEST, &self.manifest_bytes()?)
    }
}

/// An opened, verified artifact.
///
/// `Debug` deliberately omits the records and the vectors: this type holds
/// corpus TEXT, and a debug-printed shard in a log or a test failure would spill
/// document content. The identity and the shape are what a reader needs.
pub struct OpenShard {
    pub artifact_id: String,
    pub manifest: ArtifactManifest,
    records: Records,
    vectors: Option<Box<dyn VectorIndex + Send + Sync>>,
    /// Absent from older artifacts.
    documents: Option<DocumentTable>,
    parts: Option<PartList>,
    // All builds read the build specification. Only multipart lexical search compares it.
    #[cfg_attr(not(feature = "lexical-tantivy"), allow(dead_code))]
    reading: Option<Reading>,
    #[cfg(feature = "lexical-tantivy")]
    lexical: Option<crate::lexical::TantivyLexicalIndex>,
    resident_bytes: u64,
}

/// How a build read its text: the part of the build specification that every
/// part of an index must share.
#[derive(Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Reading {
    lexical_analysis: LexicalAnalysis,
    embedder: Option<Embedder>,
}

impl std::fmt::Debug for OpenShard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenShard")
            .field("artifact_id", &self.artifact_id)
            .field("chunks", &self.records.len())
            .field("vectors", &self.vectors.as_ref().map(|v| v.len()))
            .field("lexical", &self.has_lexical())
            .finish_non_exhaustive()
    }
}

impl OpenShard {
    /// Open an artifact, verifying everything before trusting anything.
    ///
    /// Order matters and is the security property: the manifest BYTES are
    /// hashed and checked against the expected id first, so a substituted
    /// manifest is caught before its own contents are used to decide what to
    /// read. Only then is it parsed, validated, and its components verified.
    pub fn open(
        store: &dyn ArtifactStore,
        expected_artifact_id: &str,
        reader: &ReaderCapabilities,
        limits: &Limits,
    ) -> Result<Self, Error> {
        let bytes = store.get_component(MANIFEST, None)?;
        crate::verify::verify_manifest_bytes(&bytes, expected_artifact_id)?;

        let manifest: ArtifactManifest = serde_json::from_slice(&bytes)
            .map_err(|e| Error::Invalid(format!("manifest does not parse: {e}")))?;
        validate_manifest(&manifest, reader, limits)?;

        let mut records = Records::default();
        let mut vectors: Option<Box<dyn VectorIndex + Send + Sync>> = None;
        let mut body = None;
        let mut index = None;
        let mut documents = None;
        let mut parts = None;
        let mut reading = None;
        #[cfg(feature = "lexical-tantivy")]
        let mut lexical = None;

        for c in &manifest.components {
            // An optional component that is absent is fine; a REQUIRED one that
            // is absent makes the artifact unusable, and both are decided from
            // the manifest rather than from what happens to be on disk.
            if !store.exists(&c.path)? {
                if c.required {
                    return Err(Error::Integrity(format!(
                        "required component {:?} is missing",
                        c.path
                    )));
                }
                continue;
            }
            let got = store.open_bytes(&c.path)?;
            verify_component(c, &got)?;
            match c.path.as_str() {
                RECORDS_BODY => body = Some(got),
                RECORDS_INDEX => index = Some(got),
                DOCUMENTS => {
                    documents = match DocumentTable::from_bytes(&got) {
                        Ok(table) => Some(table),
                        // Optional: a later format leaves the caller's list.
                        Err(Error::Unsupported(_)) => None,
                        Err(e) => return Err(e),
                    }
                }
                PART_LIST => parts = Some(crate::parts::from_bytes(&got)?),
                // Only an index in parts compares it.
                BUILD_SPEC => reading = serde_json::from_slice(&got).ok(),
                VECTOR_DATA if got.is_mapped() => {
                    vectors = Some(Box::new(FileVectorIndex::open(got)?))
                }
                VECTOR_DATA => vectors = Some(Box::new(FlatVectorIndex::from_bytes(&got)?)),
                VECTOR_DISKANN_DATA => {
                    #[cfg(feature = "vector-diskann")]
                    {
                        use crate::vector_diskann::DiskAnnVectorIndex;
                        vectors = Some(Box::new(if got.is_mapped() {
                            DiskAnnVectorIndex::open(got)?
                        } else {
                            DiskAnnVectorIndex::from_bytes(&got)?
                        }));
                    }
                    // Same rule as the lexical arm: refuse rather than serve
                    // the artifact vector-blind. In practice the envelope
                    // feature bit already refused at verify; this is the
                    // second lock on the same door.
                    #[cfg(not(feature = "vector-diskann"))]
                    {
                        return Err(Error::Unsupported(
                            "artifact carries a diskann vector index but this build has no \
                             approximate vector engine compiled in"
                                .into(),
                        ));
                    }
                }
                LEXICAL_INDEX => {
                    #[cfg(feature = "lexical-tantivy")]
                    {
                        lexical = Some(crate::lexical::TantivyLexicalIndex::open(&got)?);
                    }
                    // A reader without the engine must REFUSE rather than serve
                    // the artifact lexically-blind: half an index answering
                    // half a query is worse than an honest refusal.
                    #[cfg(not(feature = "lexical-tantivy"))]
                    {
                        return Err(Error::Unsupported(
                            "artifact carries a lexical index but this build has no lexical engine compiled in"
                                .into(),
                        ));
                    }
                }
                _ => {}
            }
        }

        // The vector index must have the order of the records.
        let mut same_order = true;
        if let (Some(b), Some(i)) = (body, index) {
            let vectors = vectors.as_deref();
            records = Records::open(b, i, |row, record| {
                let named = vectors.map(|ix| ix.chunk_id(row));
                same_order &= named.is_none_or(|id| id == Some(record.chunk_id.as_str()));
            })?;
        }
        if records.len() as u64 != manifest.counts.chunks {
            return Err(Error::Integrity(format!(
                "manifest declares {} chunks, records hold {}",
                manifest.counts.chunks,
                records.len()
            )));
        }
        // A filter selects rows. A table or a vector index in another order
        // than the records would filter by the wrong documents.
        if documents.as_ref().is_some_and(|t| !t.agrees_with(&records)) {
            return Err(Error::Integrity(
                "the document table disagrees with the records".into(),
            ));
        }
        // The vector leg is cross-checked against `counts` the way the
        // records are: a component that verified byte-for-byte can still be
        // the wrong component if the manifest's counts say something else,
        // and a leg holding fewer vectors than declared would answer vector
        // queries over a silently partial index.
        if let Some(ix) = vectors.as_ref() {
            if !same_order {
                return Err(Error::Integrity(
                    "the vector index names other passages than the records".into(),
                ));
            }
            if let Some(declared) = manifest.counts.vectors {
                if ix.len() as u64 != declared {
                    return Err(Error::Integrity(format!(
                        "manifest declares {declared} vectors, the vector index holds {}",
                        ix.len()
                    )));
                }
            }
            if let Some(dims) = manifest.counts.dimensions {
                if ix.dimensions() as u64 != dims as u64 {
                    return Err(Error::Integrity(format!(
                        "manifest declares {dims} dimensions, the vector index holds {}",
                        ix.dimensions()
                    )));
                }
            }
        }

        let held = vectors.as_ref().map_or(0, |v| v.resident_bytes())
            + documents.as_ref().map_or(0, |d| d.resident_bytes())
            + records.resident_bytes();
        let shard = Self {
            artifact_id: expected_artifact_id.to_string(),
            manifest,
            records,
            vectors,
            documents,
            parts,
            reading,
            #[cfg(feature = "lexical-tantivy")]
            lexical,
            resident_bytes: held,
        };
        shard.run_probes()?;
        Ok(shard)
    }

    /// Run the manifest's probes. Checksums show the bytes arrived; probes show
    /// the index answers.
    fn run_probes(&self) -> Result<(), Error> {
        for probe in &self.manifest.probes {
            match probe.kind {
                ProbeKind::Record if probe.id == EMPTY_RETENTION_PROBE => {
                    if !probe.expect.chunk_ids.is_empty()
                        || self.records.len() != 0
                        || self.vectors.is_some()
                    {
                        return Err(Error::Integrity(
                            "retention probe expects an empty shard".into(),
                        ));
                    }
                    #[cfg(feature = "lexical-tantivy")]
                    if self
                        .lexical
                        .as_ref()
                        .is_none_or(|index| crate::lexical::LexicalIndex::num_docs(index) != 0)
                    {
                        return Err(Error::Integrity(
                            "retention probe expects an empty lexical index".into(),
                        ));
                    }
                }
                ProbeKind::Record => {
                    for want in &probe.expect.chunk_ids {
                        if self.record(want)?.is_none() {
                            return Err(Error::Integrity(format!(
                                "probe {:?} expects chunk {want:?}, which the artifact does not hold",
                                probe.id
                            )));
                        }
                    }
                }
                // Lexical and vector probes arrive with those adapters; a probe
                // kind this reader cannot run is a refusal, never a silent skip
                // -- a probe that quietly does nothing is worse than no probe,
                // because it reports success.
                ProbeKind::Lexical | ProbeKind::Vector => {
                    return Err(Error::Unsupported(format!(
                        "probe {:?} is of kind {:?}, which this reader cannot execute",
                        probe.id, probe.kind
                    )))
                }
            }
        }
        Ok(())
    }

    /// Whether this shard can answer a lexical query.
    pub fn has_lexical(&self) -> bool {
        #[cfg(feature = "lexical-tantivy")]
        {
            self.lexical.is_some()
        }
        #[cfg(not(feature = "lexical-tantivy"))]
        {
            false
        }
    }

    /// Lexical candidates for a plan, with content demotions applied.
    ///
    /// Demotion happens HERE rather than inside the index, because the marker
    /// is tested against the record text and the lexical index deliberately
    /// does not store it -- keeping the text in one place halves the artifact
    /// and leaves one copy of the truth.
    #[cfg(feature = "lexical-tantivy")]
    pub fn lexical_candidates(
        &self,
        plan: &crate::lexical::LexicalPlan,
        limit: usize,
    ) -> Result<Vec<Candidate>, Error> {
        Ok(self.lexical_candidates_diagnosed(plan, limit)?.candidates)
    }

    /// Same selection and demotion policy, with observable candidate counts.
    #[cfg(feature = "lexical-tantivy")]
    pub fn lexical_candidates_diagnosed(
        &self,
        plan: &crate::lexical::LexicalPlan,
        limit: usize,
    ) -> Result<crate::diagnostics::CandidateBatch, Error> {
        self.lexical_candidates_in(plan, limit, None)
    }

    /// The rows that `restriction` permits, or `None` if this artifact has no
    /// table of documents. Then use [`Self::rows_of`] with a list.
    pub fn select(&self, restriction: &DocumentRestriction) -> Option<RowSet> {
        self.documents.as_ref().map(|t| t.select(restriction))
    }

    /// The rows of the documents with these ids.
    pub fn rows_of(&self, source_ids: &std::collections::HashSet<String>) -> RowSet {
        self.records.rows_of(source_ids)
    }

    /// Restrict the engine query to these rows before its candidate cut.
    #[cfg(feature = "lexical-tantivy")]
    pub fn lexical_candidates_in(
        &self,
        plan: &crate::lexical::LexicalPlan,
        limit: usize,
        allowed: Option<&std::sync::Arc<RowSet>>,
    ) -> Result<crate::diagnostics::CandidateBatch, Error> {
        self.whole()?;
        let fetch = plan.pool(limit, allowed.map(|rows| rows.len()));
        let found = self.ranked(plan, fetch, allowed, None)?;
        plan.finish(found, limit, fetch, &|id| self.record(id))
    }

    /// The engine's best passages among `allowed`, without demotions.
    /// `statistics` replaces this artifact's own figures in the scores.
    #[cfg(feature = "lexical-tantivy")]
    pub(crate) fn ranked(
        &self,
        plan: &crate::lexical::LexicalPlan,
        limit: usize,
        allowed: Option<&std::sync::Arc<RowSet>>,
        statistics: Option<&crate::lexical::Statistics>,
    ) -> Result<Vec<Candidate>, Error> {
        let chunk_id = |row| Ok(self.records.get(row)?.chunk_id);
        let allowed = allowed.map(|rows| (rows, &chunk_id as &crate::lexical::ChunkIdOf));
        self.lexical_index()?
            .lexical_candidates_in(plan, limit, allowed, statistics)
    }

    #[cfg(feature = "lexical-tantivy")]
    fn lexical_index(&self) -> Result<&crate::lexical::TantivyLexicalIndex, Error> {
        self.lexical
            .as_ref()
            .ok_or_else(|| Error::Unsupported("this artifact carries no lexical index".into()))
    }

    #[cfg(feature = "lexical-tantivy")]
    pub(crate) fn analyzer(&self) -> Result<impl FnMut(&str) -> Vec<String>, Error> {
        self.lexical_index()?.analyzer()
    }

    #[cfg(feature = "lexical-tantivy")]
    pub(crate) fn lexical_tokens(&self) -> Result<u64, Error> {
        self.lexical_index()?.tokens()
    }

    #[cfg(feature = "lexical-tantivy")]
    pub(crate) fn doc_freq(&self, term: &str) -> Result<u64, Error> {
        self.lexical_index()?.doc_freq(term)
    }

    /// Analyze text through this artifact's OWN lexical analyzer.
    ///
    /// Exposed because a query must be tokenized by the analyzer that built
    /// the index it searches — feeding another engine's lexemes to Tantivy
    /// would measure the mismatch of the two tokenizers, not the engines. The
    /// shadow candidate path uses this to derive its plan terms from the same
    /// query STRING the reference searched.
    #[cfg(feature = "lexical-tantivy")]
    pub fn analyze(&self, text: &str) -> Result<Vec<String>, Error> {
        self.lexical_index()?.analyze(text)
    }

    /// The passage with this id, read from the artifact.
    pub fn record(&self, chunk_id: &str) -> Result<Option<ChunkRecord>, Error> {
        Ok(self.row(chunk_id)?.map(|(_, record)| record))
    }

    pub(crate) fn row(&self, chunk_id: &str) -> Result<Option<(usize, ChunkRecord)>, Error> {
        self.records.find(chunk_id)
    }

    /// The other artifacts of the index that this one heads. If there are any,
    /// this artifact alone holds only some of the passages. Its own searches
    /// then refuse: search the index through [`crate::parts::OpenParts`].
    pub fn parts(&self) -> &[PartRef] {
        self.parts.as_ref().map_or(&[], |list| &list.parts)
    }

    #[cfg(feature = "lexical-tantivy")]
    pub(crate) fn reading(&self) -> Option<&Reading> {
        self.reading.as_ref()
    }

    /// Passages of the whole index that this artifact heads.
    #[cfg(feature = "lexical-tantivy")]
    pub(crate) fn index_passages(&self) -> Option<u64> {
        self.parts.as_ref().map(|list| list.passages)
    }

    fn whole(&self) -> Result<(), Error> {
        match self.parts {
            None => Ok(()),
            Some(_) => Err(Error::Invalid(
                "this artifact is one part of an index; search all its parts".into(),
            )),
        }
    }

    /// Every passage in the order of the rows, read one at a time.
    pub fn records(&self) -> impl ExactSizeIterator<Item = Result<ChunkRecord, Error>> + '_ {
        (0..self.records.len()).map(|row| self.records.get(row))
    }

    /// The number of passages.
    pub fn passages(&self) -> usize {
        self.records.len()
    }

    #[cfg(feature = "lexical-tantivy")]
    pub(crate) fn table(&self) -> &Records {
        &self.records
    }

    /// About how much memory the open artifact uses. Mapped files are not
    /// counted: the system can drop them and read them again. Measured once,
    /// when the artifact was opened.
    pub fn resident_bytes(&self) -> u64 {
        self.resident_bytes
    }

    /// Vector candidates, or an empty list when the artifact has no vector leg.
    ///
    /// Empty rather than an error: a lexical-only artifact is valid, and a
    /// caller asking both legs of a hybrid query should get the legs that
    /// exist rather than a failure.
    pub fn vector_candidates(
        &self,
        embedding: &[f32],
        limit: usize,
    ) -> Result<Vec<Candidate>, Error> {
        Ok(self
            .vector_candidates_diagnosed(embedding, limit)?
            .candidates)
    }

    pub fn vector_candidates_diagnosed(
        &self,
        embedding: &[f32],
        limit: usize,
    ) -> Result<crate::diagnostics::CandidateBatch, Error> {
        self.vector_candidates_in(embedding, limit, None)
    }

    /// Search restricted to the rows in `allowed` before the limit, or an explicit refusal
    /// from the physical engine.
    pub fn vector_candidates_in(
        &self,
        embedding: &[f32],
        limit: usize,
        allowed: Option<&RowSet>,
    ) -> Result<crate::diagnostics::CandidateBatch, Error> {
        self.whole()?;
        self.nearest(embedding, limit, allowed)
    }

    /// The nearest passages in this artifact, also if it is one of several.
    pub(crate) fn nearest(
        &self,
        embedding: &[f32],
        limit: usize,
        allowed: Option<&RowSet>,
    ) -> Result<crate::diagnostics::CandidateBatch, Error> {
        match &self.vectors {
            None => Ok(crate::diagnostics::CandidateBatch {
                candidates: Vec::new(),
                diagnostics: crate::diagnostics::CandidateDiagnostics::returned(limit, 0, 0),
            }),
            Some(ix) => {
                // Stored vectors are refused non-finite at `push`; the query
                // gets the same rule here, once, whatever engine answers it.
                // The flat scan would otherwise return every distance as NaN
                // and fall through to chunk-id order, and DiskANN would map
                // NaN to 1.0 and traverse arbitrarily — both "results" for a
                // query that means nothing.
                if embedding.iter().any(|v| !v.is_finite()) {
                    return Err(Error::Invalid(
                        "query embedding holds a non-finite value".into(),
                    ));
                }
                match allowed {
                    Some(rows) => ix.vector_candidates_in(embedding, limit, rows),
                    None => ix.vector_candidates_diagnosed(embedding, limit),
                }
            }
        }
    }

    /// Hybrid search over this shard.
    ///
    /// A convenience over the separate legs, not a place fusion hides: the legs
    /// are produced independently and fused by the engine-neutral code, and a
    /// caller that wants per-leg diagnostics can call the legs directly.
    pub fn hybrid_search(
        &self,
        lexical: &[Candidate],
        embedding: Option<&[f32]>,
        weights: &FusionWeights,
        top_k: usize,
    ) -> Result<Vec<FusedHit>, Error> {
        let vector = match embedding {
            Some(e) => self.vector_candidates(e, top_k.max(1) * 4)?,
            None => Vec::new(),
        };
        let mut hits = fuse(lexical, &vector, weights);
        hits.truncate(top_k);
        Ok(hits)
    }
}

/// The lexical component for a seal.
///
/// A binary without the engine compiled in REFUSES to seal rather than
/// producing an artifact whose manifest names an engine it does not carry.
/// Silently omitting the component would let a reduced build publish something
/// a full build would later open and find hollow. The refusal is a function so
/// that, in such a build, the rest of `seal` is not unreachable code.
#[cfg(feature = "lexical-tantivy")]
fn lexical_component(records: &[ChunkRecord], _plan: &ArtifactBuildPlan) -> Result<Vec<u8>, Error> {
    crate::lexical::build(records)
}

#[cfg(not(feature = "lexical-tantivy"))]
fn lexical_component(_records: &[ChunkRecord], plan: &ArtifactBuildPlan) -> Result<Vec<u8>, Error> {
    Err(Error::Unsupported(format!(
        "this build has no lexical engine compiled in, but the plan names {:?}; sealing would produce an artifact that claims an engine it does not carry",
        plan.lexical.engine_id
    )))
}
