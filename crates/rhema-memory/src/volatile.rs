//! The in-process [`MemoryStore`]: a mutex-protected map, no durability
//! beyond process lifetime. Backs tests and single-process embedders; the
//! markdown-file store replays the same contract.

use std::collections::BTreeMap;
use std::sync::{Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::record::{
    IdCounter, MemoryDraft, MemoryRecord, Status, check_id, compose, normalize_tags,
};
use crate::review::ReviewItem;
use crate::search::{KeywordRanker, MemoryQuery, Ranker, Ranking, select_ranked};
use crate::store::{MemoryError, MemoryStore};

/// An in-process [`MemoryStore`]. Shareable; every operation is
/// serialized by an internal mutex, so all of its mutations are atomic.
pub struct VolatileStore {
    records: Mutex<BTreeMap<String, MemoryRecord>>,
    ids: IdCounter,
    ranker: Box<dyn Ranker>,
}

impl std::fmt::Debug for VolatileStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VolatileStore")
            .field("records", &self.records)
            .finish_non_exhaustive()
    }
}

impl Default for VolatileStore {
    fn default() -> Self {
        Self {
            records: Mutex::new(BTreeMap::new()),
            ids: IdCounter::default(),
            ranker: Box::new(KeywordRanker),
        }
    }
}

impl VolatileStore {
    /// An empty store.
    pub fn new() -> Self {
        Self::default()
    }

    /// The same store with a different ranking policy. Visibility is not
    /// the ranker's to change.
    pub fn with_ranker(mut self, ranker: Box<dyn Ranker>) -> Self {
        self.ranker = ranker;
        self
    }
}

fn now_millis(now: SystemTime) -> u64 {
    now.duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

impl MemoryStore for VolatileStore {
    fn put(&self, draft: MemoryDraft) -> Result<MemoryRecord, MemoryError> {
        draft.validate()?;
        let tags = normalize_tags(&draft.tags);
        let mut records = self.records.lock().unwrap_or_else(PoisonError::into_inner);
        let now = SystemTime::now();
        let now_ms = now_millis(now);
        let draft_id = draft.id.clone();
        let (id, existing) = match draft_id {
            Some(id) => {
                let existing = records
                    .remove(&id)
                    .ok_or_else(|| MemoryError::UnknownId { id: id.clone() })?;
                (id, Some(existing))
            }
            None => {
                let id = loop {
                    let candidate = self.ids.fresh(now);
                    if !records.contains_key(&candidate) {
                        break candidate;
                    }
                };
                (id, None)
            }
        };
        let created_at = existing.as_ref().map_or(now_ms, |e| e.created_at);
        let record = compose(&draft, tags, existing, id, created_at, now_ms);
        records.insert(record.id.clone(), record.clone());
        Ok(record)
    }

    fn get(&self, id: &str) -> Result<Option<MemoryRecord>, MemoryError> {
        check_id(id)?;
        let records = self.records.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(records.get(id).cloned())
    }

    fn search(&self, query: MemoryQuery) -> Result<Vec<MemoryRecord>, MemoryError> {
        Ok(self
            .search_ranked(query)?
            .records
            .into_iter()
            .map(|ranked| ranked.record)
            .collect())
    }

    fn search_ranked(&self, query: MemoryQuery) -> Result<Ranking, MemoryError> {
        let records = self.records.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(select_ranked(
            records.values().cloned().collect(),
            &query,
            now_millis(SystemTime::now()),
            &*self.ranker,
        ))
    }

    fn forget(&self, id: &str) -> Result<bool, MemoryError> {
        check_id(id)?;
        let mut records = self.records.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(records.remove(id).is_some())
    }

    fn supersede(&self, id: &str, by: &str) -> Result<MemoryRecord, MemoryError> {
        check_id(id)?;
        check_id(by)?;
        let mut records = self.records.lock().unwrap_or_else(PoisonError::into_inner);
        let now_ms = now_millis(SystemTime::now());
        let record = records
            .get_mut(id)
            .ok_or_else(|| MemoryError::UnknownId { id: id.to_owned() })?;
        record.status = Status::Superseded {
            by: by.to_owned(),
            at: now_ms,
        };
        record.updated_at = now_ms;
        Ok(record.clone())
    }

    fn retract(&self, id: &str, why: &str) -> Result<MemoryRecord, MemoryError> {
        check_id(id)?;
        let mut records = self.records.lock().unwrap_or_else(PoisonError::into_inner);
        let now_ms = now_millis(SystemTime::now());
        let record = records
            .get_mut(id)
            .ok_or_else(|| MemoryError::UnknownId { id: id.to_owned() })?;
        record.status = Status::Retracted {
            why: why.to_owned(),
            at: now_ms,
        };
        record.updated_at = now_ms;
        Ok(record.clone())
    }

    fn verify(&self, id: &str) -> Result<MemoryRecord, MemoryError> {
        check_id(id)?;
        let mut records = self.records.lock().unwrap_or_else(PoisonError::into_inner);
        let now_ms = now_millis(SystemTime::now());
        let record = records
            .get_mut(id)
            .ok_or_else(|| MemoryError::UnknownId { id: id.to_owned() })?;
        record.verified_at = Some(now_ms);
        Ok(record.clone())
    }

    fn due_for_review(&self, now: u64) -> Result<Vec<ReviewItem>, MemoryError> {
        let records = self.records.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(crate::review::due_for_review(
            records.values().cloned().collect(),
            now,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::record::Scope;
    use crate::store_contract;

    #[test]
    fn the_contract_holds() {
        store_contract::run_all(&VolatileStore::new());
    }

    #[test]
    fn ranking_orders_terms_recency_and_tags() {
        store_contract::run_rank_orders(&VolatileStore::new());
    }

    /// The two stamps have two jobs: a verify moves only its own, so
    /// the ranker's `updated_at` tiebreak keeps measuring content age.
    /// The sleep gifts the verify its own millisecond; without it both
    /// writes can share a stamp and the comparison proves nothing.
    #[test]
    fn a_verify_refreshes_only_the_verification_stamp() {
        let store = VolatileStore::new();
        let record = store
            .put(MemoryDraft::new(Scope::Global, "still true"))
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(2));
        let verified = store.verify(&record.id).unwrap();
        assert!(
            verified.verified_at.unwrap() > record.updated_at,
            "the check's stamp moved"
        );
        assert_eq!(
            verified.updated_at, record.updated_at,
            "the write's stamp did not"
        );
    }

    #[test]
    fn a_search_reflects_the_latest_update() {
        let store = VolatileStore::new();
        let record = store
            .put(MemoryDraft::new(Scope::Global, "wasm target is v1"))
            .unwrap();
        store
            .put(MemoryDraft::new(Scope::Global, "wasm target is v2").with_id(record.id.clone()))
            .unwrap();
        let found = store.search(MemoryQuery::new("wasm")).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].body, "wasm target is v2");
        assert_eq!(found[0].created_at, record.created_at);
        assert!(found[0].updated_at >= found[0].created_at);
    }
}
