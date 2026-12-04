//! The ranking policy: cosine over stored vectors, keyword when the
//! index is not ready, a hard deadline on the query embedding.
//!
//! One rule sits ahead of the score: a query that is a record id, or a
//! token that appears in exactly one visible record, puts that record
//! first whatever its cosine. An identifier carries no topic, so its
//! vector is noise; the exact match is the only signal it has. The rule
//! fires only on a unique hit, so a record that shares no word with the
//! query still wins on meaning.

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use rhema_embedding::{EmbedRole, EmbeddingProvider, ModelId};
use rhema_memory::{
    KeywordRanker, MemoryQuery, MemoryRecord, MemoryStore, RankMode, Ranked, Ranker, Ranking,
    STOPWORDS,
};

use crate::bridge::Bridge;
use crate::cache::{Failures, QueryCache};
use crate::error::SemanticError;
use crate::hash_text;
use crate::index::{Entry, VectorIndex};

/// Time a search waits for the query vector before it answers with the
/// keyword order. One gateway call measured 367 ms at p50, so a 250 ms
/// deadline fell back on the first cold call of every session while the
/// retry, on a warm connection, fit. The next identical query is served
/// from the cache the worker fills anyway.
pub const QUERY_BUDGET: Duration = Duration::from_millis(1000);

/// How long a failed provider is left alone. A dead endpoint costs one
/// budget, not one per search.
pub const ERROR_TTL: Duration = Duration::from_secs(30);

/// Query vectors kept in memory, least recently used evicted first.
pub const QUERY_CACHE: usize = 512;

/// The knobs a caller can turn. The defaults are the constants above.
#[derive(Clone, Debug)]
pub struct SemanticConfig {
    /// How long a search waits for the query embedding.
    pub query_budget: Duration,
    /// How long after a provider failure searches stop asking.
    pub error_ttl: Duration,
    /// How many query vectors to keep.
    pub query_cache: usize,
}

impl Default for SemanticConfig {
    fn default() -> Self {
        Self {
            query_budget: QUERY_BUDGET,
            error_ttl: ERROR_TTL,
            query_cache: QUERY_CACHE,
        }
    }
}

/// How much of the index is current. The settings card reads this; the
/// ranker answers with keywords until every record has a vector.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IndexStatus {
    /// Some records still need a vector: `ready` of `total`.
    Warming {
        /// Records with a current vector.
        ready: usize,
        /// Records seen by the last `observe`.
        total: usize,
    },
    /// Every record has a current vector.
    Warm {
        /// Records in the index.
        total: usize,
    },
}

impl IndexStatus {
    /// Whether every record has a vector.
    pub fn is_warm(&self) -> bool {
        matches!(self, Self::Warm { .. })
    }
}

/// A record waiting for its vector.
#[derive(Clone)]
struct Pending {
    text: String,
    hash: [u8; 32],
    updated_at: u64,
}

struct State {
    index: VectorIndex,
    pending: BTreeMap<String, Pending>,
    total: usize,
    ready: usize,
}

/// Semantic recall over a [`rhema_memory::MemoryStore`].
///
/// It implements [`Ranker`], so it composes with any store through
/// `with_ranker`. Visibility stays the store's: the ranker only sees
/// the records that already passed the window, status, freshness,
/// scope, and tag rules.
pub struct SemanticRanker {
    id: ModelId,
    config: SemanticConfig,
    embedder: Arc<dyn EmbeddingProvider>,
    state: Mutex<State>,
    cache: Arc<Mutex<QueryCache>>,
    failures: Arc<Failures>,
    bridge: Option<Bridge>,
}

impl SemanticRanker {
    /// Opens or starts the index for `embedder` under `index_dir`,
    /// with the default timing.
    pub fn open(
        embedder: Arc<dyn EmbeddingProvider>,
        index_dir: impl Into<PathBuf>,
    ) -> Result<Arc<Self>, SemanticError> {
        Self::open_with(embedder, index_dir, SemanticConfig::default())
    }

    /// Opens with explicit timing. A model id of zero dimensions is
    /// refused: every vector would be empty and every score equal.
    pub fn open_with(
        embedder: Arc<dyn EmbeddingProvider>,
        index_dir: impl Into<PathBuf>,
        config: SemanticConfig,
    ) -> Result<Arc<Self>, SemanticError> {
        let id = embedder.id();
        if id.dim == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "the model id declares 0 dimensions",
            )
            .into());
        }
        let index = VectorIndex::open(&index_dir.into(), &id)?;
        let cache = Arc::new(Mutex::new(QueryCache::new(config.query_cache)));
        let failures = Arc::new(Failures::default());
        let bridge = Bridge::spawn(
            Arc::clone(&embedder),
            id.clone(),
            Arc::clone(&cache),
            Arc::clone(&failures),
        );
        Ok(Arc::new(Self {
            id,
            config,
            embedder,
            state: Mutex::new(State {
                index,
                pending: BTreeMap::new(),
                total: 0,
                ready: 0,
            }),
            cache,
            failures,
            bridge,
        }))
    }

    /// The model and configuration every vector here was made with.
    pub fn model_id(&self) -> &ModelId {
        &self.id
    }

    /// How much of the index is current.
    pub fn status(&self) -> IndexStatus {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let total = state.total;
        let ready = state.ready.min(total);
        if total == 0 || ready >= total {
            IndexStatus::Warm { total }
        } else {
            IndexStatus::Warming { ready, total }
        }
    }

    /// The ids whose vector is missing or stale, with the text to
    /// embed, sorted by id. The warm job chunks this into batches of
    /// whatever the provider accepts and feeds each answer back to
    /// [`Self::ingest`].
    pub fn pending(&self) -> Vec<(String, String)> {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state
            .pending
            .iter()
            .map(|(id, pending)| (id.clone(), pending.text.clone()))
            .collect()
    }

    /// Stores the vectors for ids the last `observe` queued, normalized,
    /// and writes the index once. Ids that are no longer pending (the
    /// record vanished, or a newer text replaced this batch) are
    /// skipped and not counted.
    pub fn ingest(&self, batch: Vec<(String, Vec<f32>)>) -> Result<usize, SemanticError> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let mut stored = 0;
        for (id, vector) in batch {
            let Some(pending) = state.pending.get(&id).cloned() else {
                continue;
            };
            if vector.len() != self.id.dim {
                return Err(SemanticError::Dim {
                    expected: self.id.dim,
                    got: vector.len(),
                });
            }
            state.index.insert(
                id.clone(),
                Entry {
                    updated_at: pending.updated_at,
                    hash: pending.hash,
                    vector: normalized(vector),
                },
            );
            state.pending.remove(&id);
            stored += 1;
        }
        if stored > 0 {
            state.index.save()?;
            state.ready = state.ready.saturating_add(stored);
        }
        Ok(stored)
    }

    /// Embeds up to `batch` of the pending records and stores their
    /// vectors, as documents. The warm job loops this until
    /// [`Self::pending`] is empty; the vectors of a record that changed
    /// while the batch was in flight are dropped, so a stale text never
    /// marks a newer one indexed. `Ok(0)` means nothing was stored:
    /// either no record was pending, or every one in the batch moved.
    pub async fn warm_once(&self, batch: usize) -> Result<usize, SemanticError> {
        let chunk: Vec<(String, String)> = self.pending().into_iter().take(batch.max(1)).collect();
        if chunk.is_empty() {
            return Ok(0);
        }
        let texts: Vec<String> = chunk.iter().map(|(_, text)| text.clone()).collect();
        let vectors = self.embedder.embed(EmbedRole::Document, &texts).await?;
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let current: Vec<(String, Vec<f32>)> = chunk
            .into_iter()
            .zip(vectors)
            .filter(|((id, text), _)| {
                state
                    .pending
                    .get(id)
                    .is_some_and(|pending| pending.text == *text)
            })
            .map(|((id, _), vector)| (id, vector))
            .collect();
        drop(state);
        self.ingest(current)
    }

    /// Whether every observed record has a current vector.
    pub fn is_warm(&self) -> bool {
        self.status().is_warm()
    }

    /// Runs one empty search through `store`, which is what makes the
    /// store call [`Ranker::observe`] on its raw record set. The warm
    /// job calls this once at boot and after a write it wants indexed;
    /// the returned records are discarded.
    pub fn refresh(&self, store: &dyn MemoryStore) -> Result<(), SemanticError> {
        store.search(MemoryQuery::new(""))?;
        Ok(())
    }

    /// The query vector, or why vectors cannot answer this call. Every
    /// reason becomes the keyword fallback's note in the tool reply.
    fn query_vector(&self, text: &str) -> Result<Vec<f32>, &'static str> {
        let key = crate::hash_key(text);
        if let Some(vector) = self
            .cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(key)
        {
            return Ok(vector);
        }
        if self.failures.active(self.config.error_ttl) {
            return Err("the embedding provider failed recently");
        }
        let Some(bridge) = self.bridge.as_ref() else {
            return Err("no embedding worker is running");
        };
        match bridge.ask(text.to_owned(), self.config.query_budget) {
            Some(Ok(vector)) => Ok(vector),
            Some(Err(_)) => Err("the embedding provider failed"),
            None => Err("the query embedding did not arrive in time"),
        }
    }
}

impl Ranker for SemanticRanker {
    fn rank(&self, candidates: Vec<MemoryRecord>, query: &MemoryQuery) -> Ranking {
        if query.text.trim().is_empty() {
            return KeywordRanker.rank(candidates, query);
        }
        let exact = exact_hit(&candidates, &query.text);
        let mut vector = match self.query_vector(&query.text) {
            Ok(vector) => vector,
            Err(reason) => return fallback(candidates, query, reason),
        };
        normalize_in_place(&mut vector);
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if candidates
            .iter()
            .any(|record| !state.index.contains(&record.id))
        {
            drop(state);
            return fallback(candidates, query, "the index is still warming");
        }
        let exact_id = exact.as_deref();
        let scored: Vec<(f32, bool, MemoryRecord)> = candidates
            .into_iter()
            .filter_map(|record| {
                let score = state
                    .index
                    .get(&record.id)
                    .map_or(0.0, |entry| dot(&vector, &entry.vector));
                // An exact hit stays even at a zero or negative cosine:
                // the vector has nothing to say about an identifier, and
                // dropping it would make the one reliable signal the
                // only one that cannot answer.
                let keep = score > 0.0 || exact_id == Some(record.id.as_str());
                keep.then_some((score, record.status.is_dead(), record))
            })
            .collect();
        drop(state);
        finish(scored, query.limit, exact_id)
    }

    fn observe(&self, records: &[MemoryRecord]) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let mut ready = 0;
        let mut seen: HashSet<&str> = HashSet::with_capacity(records.len());
        for record in records {
            seen.insert(record.id.as_str());
            if state.pending.contains_key(&record.id) {
                continue;
            }
            if state
                .index
                .get(&record.id)
                .is_some_and(|entry| entry.updated_at == record.updated_at)
            {
                ready += 1;
                continue;
            }
            let text = embed_text(record);
            let hash = hash_text(&text);
            if state
                .index
                .get(&record.id)
                .is_some_and(|entry| entry.hash == hash)
            {
                state.index.touch(&record.id, record.updated_at);
                ready += 1;
                continue;
            }
            state.pending.insert(
                record.id.clone(),
                Pending {
                    text,
                    hash,
                    updated_at: record.updated_at,
                },
            );
        }
        state.index.retain(&seen);
        state.pending.retain(|id, _| seen.contains(id.as_str()));
        drop(seen);
        state.total = records.len();
        state.ready = ready;
    }
}

/// What gets embedded for a record: the body, then the tags, then the
/// subject. One function so the warm job cannot compose a different
/// string than the ranker hashed.
pub fn embed_text(record: &MemoryRecord) -> String {
    let mut text = String::with_capacity(record.body.len() + 32);
    text.push_str(&record.body);
    if !record.tags.is_empty() {
        text.push_str("\ntags: ");
        text.push_str(&record.tags.join(" "));
    }
    if let Some(subject) = &record.subject {
        text.push_str("\nsubject: ");
        text.push_str(subject);
    }
    text
}

fn normalized(mut vector: Vec<f32>) -> Vec<f32> {
    normalize_in_place(&mut vector);
    vector
}

fn normalize_in_place(vector: &mut [f32]) {
    let norm = vector.iter().map(|value| value * value).sum::<f32>().sqrt();
    if norm > 0.0 && norm.is_finite() {
        for value in vector {
            *value /= norm;
        }
    }
}

fn dot(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

/// The tail every ranker owes: dead below live, then score, then
/// recency, then id, truncated to the limit.
fn finish(mut scored: Vec<(f32, bool, MemoryRecord)>, limit: u32, exact: Option<&str>) -> Ranking {
    scored.sort_by(|a, b| {
        a.1.cmp(&b.1)
            .then_with(|| is_exact(&b.2, exact).cmp(&is_exact(&a.2, exact)))
            .then_with(|| b.0.total_cmp(&a.0))
            .then_with(|| b.2.updated_at.cmp(&a.2.updated_at))
            .then_with(|| b.2.id.cmp(&a.2.id))
    });
    scored.truncate(limit as usize);
    Ranking {
        records: scored
            .into_iter()
            .map(|(score, _, record)| Ranked {
                record,
                score: Some(score),
            })
            .collect(),
        mode: RankMode::Semantic,
    }
}

fn is_exact(record: &MemoryRecord, exact: Option<&str>) -> bool {
    exact.is_some_and(|id| record.id == id)
}

/// The record an exact query names: the id itself, or the one visible
/// record containing a token the query repeats. `None` unless exactly
/// one record answers, so an ambiguous token leaves the order to the
/// vectors.
fn exact_hit(candidates: &[MemoryRecord], text: &str) -> Option<String> {
    let query = text.trim();
    if query.is_empty() {
        return None;
    }
    if let Some(record) = candidates.iter().find(|record| record.id == query) {
        return Some(record.id.clone());
    }
    let tokens: Vec<String> = query
        .to_lowercase()
        .split_whitespace()
        .filter(|token| token.chars().count() >= 3 && !STOPWORDS.contains(token))
        .map(str::to_owned)
        .collect();
    for token in tokens {
        let mut hits = candidates.iter().filter(|record| mentions(record, &token));
        let Some(first) = hits.next() else {
            continue;
        };
        if hits.next().is_none() {
            return Some(first.id.clone());
        }
    }
    None
}

/// Presence only, in body, tags, or subject. The id is compared by
/// equality above, never by substring: an id is a name, not prose.
fn mentions(record: &MemoryRecord, token: &str) -> bool {
    record
        .tags
        .iter()
        .any(|tag| tag.to_lowercase().contains(token))
        || record.body.to_lowercase().contains(token)
        || record
            .subject
            .as_deref()
            .is_some_and(|subject| subject.to_lowercase().contains(token))
}

/// The keyword order, labeled with why vectors did not answer.
fn fallback(candidates: Vec<MemoryRecord>, query: &MemoryQuery, reason: &'static str) -> Ranking {
    let mut ranking = KeywordRanker.rank(candidates, query);
    ranking.mode = RankMode::Fallback(reason);
    ranking
}

#[cfg(test)]
mod tests {
    use super::*;
    use rhema_memory::{Decay, Scope, Source, Status};

    fn record(id: &str, body: &str) -> MemoryRecord {
        MemoryRecord {
            id: id.to_owned(),
            scope: Scope::Global,
            tags: Vec::new(),
            body: body.to_owned(),
            created_at: 0,
            updated_at: 1,
            valid_from: 0,
            valid_until: None,
            decay: Decay::Permanent,
            source: Source::default(),
            subject: None,
            status: Status::Active,
            verified_at: None,
            verify_hint: None,
        }
    }

    #[test]
    fn a_record_id_is_an_exact_hit() {
        let records = [
            record("20261124T231045-00000001", "a deploy note"),
            record("20261124T240000-00000002", "another note"),
        ];
        assert_eq!(
            exact_hit(&records, " 20261124T231045-00000001 "),
            Some("20261124T231045-00000001".to_owned())
        );
    }

    #[test]
    fn a_token_in_exactly_one_record_is_an_exact_hit() {
        let records = [
            record("a", "the ci failed on llvm-profdata"),
            record("b", "the clang toolchain"),
        ];
        assert_eq!(
            exact_hit(&records, "llvm-profdata clang CPython build"),
            Some("a".to_owned())
        );
    }

    #[test]
    fn a_token_in_two_records_leaves_the_order_to_vectors() {
        let records = [
            record("a", "bought the house in Toulouse"),
            record("b", "looking in Toulouse again"),
        ];
        assert_eq!(exact_hit(&records, "Toulouse"), None);
    }

    #[test]
    fn a_stopword_is_never_an_exact_hit() {
        let records = [record("a", "the only record"), record("b", "another")];
        assert_eq!(exact_hit(&records, "the"), None);
    }

    #[test]
    fn an_unknown_token_does_not_stop_the_scan() {
        // "what" hits nothing; "orcaslicer" hits one record.
        let records = [record("a", "orcaslicer ci"), record("b", "other")];
        assert_eq!(exact_hit(&records, "what orcaslicer"), Some("a".to_owned()));
    }
}
