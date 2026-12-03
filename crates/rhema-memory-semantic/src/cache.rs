//! Two small pieces of mutable state the ranker keeps: the query
//! vectors it has already paid for, and the last failure.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use rhema_embedding::EmbedError;

/// Least-recently-used vectors, keyed by a hash of the query text. The
/// cache belongs to one ranker and therefore one model id, so the text
/// alone is the key.
pub(crate) struct QueryCache {
    entries: HashMap<u64, Cached>,
    used: u64,
    capacity: usize,
}

struct Cached {
    vector: Vec<f32>,
    used: u64,
}

impl QueryCache {
    pub(crate) fn new(capacity: usize) -> Self {
        Self {
            entries: HashMap::new(),
            used: 0,
            capacity,
        }
    }

    pub(crate) fn get(&mut self, key: u64) -> Option<Vec<f32>> {
        self.used = self.used.wrapping_add(1);
        let used = self.used;
        let entry = self.entries.get_mut(&key)?;
        entry.used = used;
        Some(entry.vector.clone())
    }

    pub(crate) fn put(&mut self, key: u64, vector: Vec<f32>) {
        if self.capacity == 0 {
            return;
        }
        self.used = self.used.wrapping_add(1);
        if self.entries.len() >= self.capacity
            && !self.entries.contains_key(&key)
            && let Some(stale) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.used)
                .map(|(key, _)| *key)
        {
            self.entries.remove(&stale);
        }
        self.entries.insert(
            key,
            Cached {
                vector,
                used: self.used,
            },
        );
    }
}

/// The provider's last failure and when it happened. While the cooldown
/// runs, a search does not ask again: a dead endpoint costs one budget,
/// not one per query.
#[derive(Default)]
pub(crate) struct Failures {
    last: Mutex<Option<(Instant, EmbedError)>>,
}

impl Failures {
    pub(crate) fn active(&self, ttl: Duration) -> bool {
        let last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
        last.as_ref().is_some_and(|(at, _)| at.elapsed() < ttl)
    }

    pub(crate) fn record(&self, error: EmbedError) {
        *self.last.lock().unwrap_or_else(PoisonError::into_inner) = Some((Instant::now(), error));
    }

    pub(crate) fn clear(&self) {
        *self.last.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }
}
