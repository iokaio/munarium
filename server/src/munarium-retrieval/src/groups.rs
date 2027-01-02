// SPDX-License-Identifier: Apache-2.0
//! One index over several groups of processes.
//!
//! A part of an index belongs to exactly one group, and every process of a
//! group holds the same parts. Each group gives the word figures and the best
//! passages of its parts. Added up and merged here they are the answer that one
//! process with all parts would give: the same passages, scores and order.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use futures_util::future::try_join_all;
use munarium_datastore::diagnostics::CandidateBatch;
use munarium_datastore::lexical::{words_of, LexicalPlan, Statistics};
use munarium_datastore::parts::{merge_nearest, merge_words, FoundWords, IndexList};
use munarium_datastore::records::ChunkRecord;
use munarium_datastore::ArtifactCacheKey;
use sha2::{Digest as _, Sha256};

use crate::executor::{lexical_plan, passage, rank, ArtifactExecution, Legs, TextPayload};
use crate::holders::{IndexQuery, NamedArtifact, Unanswered};
use crate::shadow::PhaseLatency;

/// A named list of groups. Where a part is follows from it alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Division {
    name: String,
    /// Each with the start value of its weights.
    groups: Vec<(String, u64)>,
    digest: String,
}

impl Division {
    /// `digest` names the exact list. Two processes work together only with the
    /// same.
    pub fn new(name: String, groups: Vec<String>, digest: String) -> Self {
        let start = |group: &String| {
            let hash = Sha256::digest(group);
            hash.iter()
                .take(8)
                .fold(0, |n, byte| n << 8 | u64::from(*byte))
        };
        let groups = groups.into_iter().map(|g| (start(&g), g));
        Self {
            name,
            groups: groups.map(|(start, group)| (group, start)).collect(),
            digest,
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn digest(&self) -> &str {
        &self.digest
    }

    fn group(&self, at: usize) -> &str {
        self.groups.get(at).map_or("", |(name, _)| name)
    }

    /// The group of an artifact: the one with the highest weight for it. Another
    /// group takes its share of the artifacts from all others, and the rest
    /// stays where it is. Every release must calculate the same.
    pub fn group_of(&self, artifact_id: &str) -> usize {
        // FNV-1a, and then the last step of SplitMix64 for each group.
        let id = artifact_id
            .bytes()
            .fold(0xcbf2_9ce4_8422_2325, |n: u64, byte| {
                (n ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
            });
        let weight = |start: u64| {
            let n = id ^ start;
            let n = (n ^ n >> 30).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            let n = (n ^ n >> 27).wrapping_mul(0x94d0_49bb_1331_11eb);
            n ^ n >> 31
        };
        let groups = self.groups.iter().enumerate();
        let best = groups.max_by_key(|(_, (name, start))| (weight(*start), name));
        best.map_or(0, |(at, _)| at)
    }

    /// The places of the artifacts that `group` holds.
    pub fn share_of(&self, group: &str, artifacts: &[NamedArtifact]) -> Vec<usize> {
        let own = |a: &NamedArtifact| self.group(self.group_of(&a.artifact_id)) == group;
        let places = artifacts.iter().enumerate();
        places.filter(|(_, a)| own(a)).map(|(at, _)| at).collect()
    }

    /// Every group that holds some of the artifacts, with their places.
    pub fn divide(&self, artifacts: &[NamedArtifact]) -> Vec<(usize, Vec<usize>)> {
        let mut shares = std::collections::BTreeMap::<usize, Vec<usize>>::new();
        for (at, artifact) in artifacts.iter().enumerate() {
            let group = self.group_of(&artifact.artifact_id);
            shares.entry(group).or_default().push(at);
        }
        shares.into_iter().collect()
    }
}

/// The group of this process, in each list that it knows.
#[derive(Debug, Clone)]
pub struct Share {
    pub group: String,
    pub divisions: Vec<Division>,
}

impl Share {
    pub fn division(&self, digest: &str) -> Option<&Division> {
        self.divisions.iter().find(|d| d.digest == digest)
    }

    /// The places that this process holds, once for each different share.
    pub fn of(&self, artifacts: &[NamedArtifact]) -> Vec<Vec<usize>> {
        let shares = self
            .divisions
            .iter()
            .map(|d| d.share_of(&self.group, artifacts));
        let mut shares: Vec<_> = shares.filter(|places| !places.is_empty()).collect();
        shares.sort();
        shares.dedup();
        shares
    }
}

/// What the heads of divided indexes say. A process that lacks the head still
/// needs it, to know which passages of its own parts count.
#[derive(Debug, Default)]
pub struct IndexLists(Mutex<HashMap<ArtifactCacheKey, Arc<IndexList>>>);

impl IndexLists {
    fn lists(&self) -> std::sync::MutexGuard<'_, HashMap<ArtifactCacheKey, Arc<IndexList>>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn get(&self, head: &ArtifactCacheKey) -> Option<Arc<IndexList>> {
        self.lists().get(head).cloned()
    }

    pub fn insert(&self, head: ArtifactCacheKey, list: IndexList) -> Arc<IndexList> {
        let list = Arc::new(list);
        self.lists().insert(head, Arc::clone(&list));
        list
    }

    /// Forget the lists of all other indexes.
    pub fn keep(&self, heads: &std::collections::HashSet<ArtifactCacheKey>) {
        self.lists().retain(|head, _| heads.contains(head));
    }
}

/// What a group is asked about its parts.
#[derive(Debug, Clone)]
pub enum Step {
    /// The figures about the words of the question.
    Figures,
    /// The best passages, with the figures of the whole index. They are absent
    /// if the question has no words.
    Find(Option<Statistics>),
    /// Passages by id.
    Read(Vec<String>),
}

#[derive(Debug)]
pub struct PartAnswer {
    /// The artifacts that were searched.
    pub places: Vec<usize>,
    /// [`munarium_datastore::parts::OpenParts::reading`] of them.
    pub reading: String,
    /// The passages that the whole index has, as its head says.
    pub passages: u64,
    pub given: Given,
}

#[derive(Debug)]
pub enum Given {
    Figures(Statistics),
    Found(Found),
    /// The index makes other words of the question than the one who asked.
    OtherWords,
    /// In the order of the question, each with the place of its artifact.
    Passages(Vec<Option<(usize, ChunkRecord)>>),
}

#[derive(Debug, Default)]
pub struct Found {
    pub words: Option<FoundWords>,
    pub nearest: Option<CandidateBatch>,
    pub lexical_ms: f64,
    pub vector_ms: f64,
}

/// The processes of each group of a [`Division`].
#[async_trait::async_trait]
pub trait Groups: Send + Sync {
    async fn ask(
        &self,
        group: usize,
        query: &IndexQuery,
        step: &Step,
    ) -> Result<PartAnswer, Unanswered>;
}

/// Word figures of indexes that were asked before. An index never changes, so
/// they stay right. Those that nobody used for longest go first.
pub struct KnownFigures {
    most_bytes: usize,
    known: Mutex<Known>,
}

#[derive(Default)]
struct Known {
    indexes: HashMap<ArtifactCacheKey, IndexFigures>,
    bytes: usize,
    uses: u64,
}

struct IndexFigures {
    passages: u64,
    tokens: u64,
    words: HashMap<String, u64>,
    bytes: usize,
    last_use: u64,
}

impl KnownFigures {
    pub fn new(most_bytes: usize) -> Self {
        Self {
            most_bytes,
            known: Mutex::default(),
        }
    }

    fn known(&self) -> std::sync::MutexGuard<'_, Known> {
        self.known
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// About how many bytes the figures take.
    pub fn bytes(&self) -> usize {
        self.known().bytes
    }

    /// `None` if one of the words is not known.
    fn get(&self, head: &ArtifactCacheKey, words: &[String]) -> Option<Statistics> {
        let known = &mut *self.known();
        let index = known.indexes.get_mut(head)?;
        known.uses += 1;
        index.last_use = known.uses;
        let found = words
            .iter()
            .map(|w| Some((w.clone(), *index.words.get(w)?)));
        Some(Statistics {
            passages: index.passages,
            tokens: index.tokens,
            doc_freq: found.collect::<Option<_>>()?,
        })
    }

    fn add(&self, head: &ArtifactCacheKey, figures: &Statistics) {
        let known = &mut *self.known();
        known.uses += 1;
        let index = known.indexes.entry(head.clone()).or_insert_with(|| {
            let bytes = 256 + head.to_string().len();
            known.bytes += bytes;
            IndexFigures {
                passages: figures.passages,
                tokens: figures.tokens,
                words: HashMap::new(),
                bytes,
                last_use: 0,
            }
        });
        index.last_use = known.uses;
        for (word, found) in &figures.doc_freq {
            if index.words.insert(word.clone(), *found).is_none() {
                // The word, its figure and its place in the table.
                let bytes = word.len() + 64;
                index.bytes += bytes;
                known.bytes += bytes;
            }
        }
        while known.bytes > self.most_bytes {
            let oldest = known.indexes.iter().min_by_key(|(_, index)| index.last_use);
            let Some(head) = oldest.map(|(head, _)| head.clone()) else {
                break;
            };
            let gone = known.indexes.remove(&head);
            known.bytes -= gone.map_or(0, |index| index.bytes);
        }
    }
}

/// The groups that one index is divided over.
struct Divided<'a> {
    groups: &'a dyn Groups,
    division: &'a Division,
    query: &'a IndexQuery,
    shares: Vec<(usize, Vec<usize>)>,
}

impl Divided<'_> {
    /// Ask every group at the same time. One without an answer ends all.
    async fn ask(&self, step: &Step) -> Result<Vec<PartAnswer>, Unanswered> {
        let asked = self.shares.iter().map(|(group, places)| async move {
            let answer = self.groups.ask(*group, self.query, step).await;
            answer
                .and_then(|answer| match answer.places == *places {
                    true => Ok(answer),
                    false => Err(Unanswered::NotHeld("it searched other parts".into())),
                })
                .map_err(|why| self.named(*group, why))
        });
        let answers = try_join_all(asked).await?;
        let Some(first) = answers.first() else {
            return Err(Unanswered::Refused("the search names no artifact".into()));
        };
        let same = |a: &PartAnswer| a.reading == first.reading && a.passages == first.passages;
        if !answers.iter().all(same) {
            return Err(Unanswered::NotHeld(
                "the groups of search Servers read the index differently".into(),
            ));
        }
        Ok(answers)
    }

    async fn read(
        &self,
        wanted: HashMap<usize, Vec<String>>,
    ) -> Result<HashMap<String, (usize, ChunkRecord)>, Unanswered> {
        let asked = wanted.into_iter().map(|(group, ids)| async move {
            let step = Step::Read(ids);
            let answer = self.groups.ask(group, self.query, &step).await;
            match (answer.map_err(|why| self.named(group, why))?.given, step) {
                (Given::Passages(found), Step::Read(ids)) if found.len() == ids.len() => {
                    let found = ids.into_iter().zip(found);
                    Ok(found
                        .filter_map(|(id, p)| Some((id, p?)))
                        .collect::<Vec<_>>())
                }
                _ => Err(unexpected()),
            }
        });
        Ok(try_join_all(asked).await?.into_iter().flatten().collect())
    }

    fn named(&self, group: usize, why: Unanswered) -> Unanswered {
        let name = self.division.group(group);
        match why {
            Unanswered::NotHeld(why) => Unanswered::NotHeld(format!("search group {name}: {why}")),
            other => other,
        }
    }

    async fn figures(&self) -> Result<Statistics, Unanswered> {
        let mut sum: Option<Statistics> = None;
        let mut passages = 0;
        for answer in self.ask(&Step::Figures).await? {
            passages = answer.passages;
            let Given::Figures(figures) = answer.given else {
                return Err(unexpected());
            };
            match &mut sum {
                None => sum = Some(figures),
                Some(sum) => sum
                    .add(&figures)
                    .map_err(|e| Unanswered::NotHeld(e.to_string()))?,
            }
        }
        // A part that is missing everywhere would otherwise shorten the answer.
        sum.filter(|sum| sum.passages == passages).ok_or_else(|| {
            Unanswered::NotHeld("the search groups do not have every part of the index".into())
        })
    }

    /// `None` if a group makes other words of the question.
    async fn find(&self, figures: Option<Statistics>) -> Result<Option<Vec<Found>>, Unanswered> {
        let mut all = Vec::with_capacity(self.shares.len());
        for answer in self.ask(&Step::Find(figures)).await? {
            match answer.given {
                Given::Found(found) => all.push(found),
                Given::OtherWords => return Ok(None),
                _ => return Err(unexpected()),
            }
        }
        Ok(Some(all))
    }
}

fn unexpected() -> Unanswered {
    Unanswered::NotHeld("a search Server answered another question".into())
}

/// Search an index whose artifacts are in several groups.
pub async fn search(
    groups: &dyn Groups,
    division: &Division,
    query: &IndexQuery,
    known: &KnownFigures,
) -> Result<ArtifactExecution, Unanswered> {
    let started = Instant::now();
    let prepared = &query.prepared;
    let divided = Divided {
        groups,
        division,
        query,
        shares: division.divide(&query.artifacts),
    };
    let refused = |e: munarium_datastore::Error| Unanswered::Refused(e.to_string());
    let head = query
        .head()
        .ok_or_else(|| Unanswered::Refused("the search names no artifact".into()))?;
    let plan = match &prepared.lexical {
        None => None,
        Some(plan) => Some(lexical_plan(plan, |text| Ok(words_of(text))).map_err(refused)?),
    };
    let found = match &plan {
        None => divided.find(None).await?,
        Some(plan) => {
            let words: Vec<String> = plan.terms.iter().map(|term| term.text.clone()).collect();
            let found = match known.get(&head, &words) {
                Some(figures) => divided.find(Some(figures)).await?,
                None => None,
            };
            match found {
                Some(found) => Some(found),
                None => {
                    let figures = divided.figures().await?;
                    known.add(&head, &figures);
                    divided.find(Some(figures)).await?
                }
            }
        }
    };
    let found = found.ok_or_else(unexpected)?;
    let mut group_of = HashMap::new();
    for ((group, _), found) in divided.shares.iter().zip(&found) {
        let words = found.words.iter().flat_map(|w| &w.passages);
        let near = found.nearest.iter().flat_map(|n| &n.candidates);
        for id in words.map(|p| &p.chunk_id).chain(near.map(|c| &c.chunk_id)) {
            if *group_of.entry(id.clone()).or_insert(*group) != *group {
                return Err(Unanswered::NotHeld(format!(
                    "passage {id} is in two groups of search Servers; build the index again"
                )));
            }
        }
    }
    let (fused, mut latency) = merge(query, plan.as_ref(), found).fuse(prepared);

    let mut wanted = HashMap::<usize, Vec<String>>::new();
    for hit in &fused {
        let group = *group_of.get(&hit.chunk_id).ok_or_else(unexpected)?;
        wanted.entry(group).or_default().push(hit.chunk_id.clone());
    }
    let mut passages = divided.read(wanted).await?;
    let (mut hits, mut hit_parts) = (Vec::new(), Vec::new());
    for found in &fused {
        // It was found a moment ago in an index that never changes.
        let (at, record) = passages.remove(&found.chunk_id).ok_or_else(unexpected)?;
        let mut hit = passage(record, TextPayload::Served);
        rank(&mut hit, found);
        hits.push(hit);
        hit_parts.push(at);
    }
    latency.total_ms = started.elapsed().as_secs_f64() * 1000.0;
    Ok(ArtifactExecution {
        artifact_id: head.artifact_id,
        engine: String::new(),
        hits,
        latency,
        artifacts: query.artifacts.clone(),
        hit_parts,
        admission: Vec::new(),
    })
}

/// Passages by id, each from the artifact at the given place. One that does not
/// count in the index is absent.
pub async fn read(
    groups: &dyn Groups,
    division: &Division,
    query: &IndexQuery,
    wanted: &[(usize, String)],
) -> Result<HashMap<String, (usize, ChunkRecord)>, Unanswered> {
    let divided = Divided {
        groups,
        division,
        query,
        shares: division.divide(&query.artifacts),
    };
    let mut by_group = HashMap::<usize, Vec<String>>::new();
    for (at, id) in wanted {
        let artifact = query.artifacts.get(*at).ok_or_else(|| {
            Unanswered::Refused("a passage names no artifact of the index".into())
        })?;
        let group = division.group_of(&artifact.artifact_id);
        by_group.entry(group).or_default().push(id.clone());
    }
    divided.read(by_group).await
}

fn merge(query: &IndexQuery, plan: Option<&LexicalPlan>, found: Vec<Found>) -> Legs {
    let prepared = &query.prepared;
    let size = |n: i64| usize::try_from(n).unwrap_or(0);
    let longest = |of: fn(&Found) -> f64| found.iter().map(of).fold(0.0, f64::max);
    let (lexical_ms, vector_ms) = (longest(|f| f.lexical_ms), longest(|f| f.vector_ms));
    let (words, nearest): (Vec<_>, Vec<_>) =
        found.into_iter().map(|f| (f.words, f.nearest)).unzip();
    let words = plan.map(|plan| {
        let limit = size(prepared.lexical_candidates);
        let found = words.into_iter().flatten();
        merge_words(plan, limit, query.facts.is_some(), found)
    });
    let nearest = prepared.embedding.as_ref().map(|_| {
        let found = nearest.into_iter().flatten().collect();
        merge_nearest(size(prepared.vector_candidates), found)
    });
    let split = |batch: Option<CandidateBatch>| match batch {
        None => (Vec::new(), None),
        Some(batch) => (batch.candidates, Some(Box::new(batch.diagnostics))),
    };
    let (lexical, lexical_work) = split(words);
    let (vector, vector_work) = split(nearest);
    Legs {
        lexical,
        vector,
        latency: PhaseLatency {
            lexical_work,
            vector_work,
            lexical_ms,
            vector_ms,
            ..PhaseLatency::default()
        },
    }
}

#[cfg(test)]
mod tests;
