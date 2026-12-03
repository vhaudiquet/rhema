//! The one place sync meets async: a search runs on the store's
//! synchronous path, the provider is async, so a dedicated thread owns
//! a current-thread runtime and answers query embeddings from a
//! bounded queue.
//!
//! A query that misses the cache is sent to that thread and waited on
//! for at most the configured budget. The worker keeps going after the
//! caller gives up and writes the vector into the cache when it
//! arrives, so the next identical query is semantic even when the
//! first one fell back to keywords.

use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use rhema_embedding::{EmbedError, EmbedRole, EmbeddingProvider, ModelId};

use crate::cache::{Failures, QueryCache};

/// The queue depth. A search never waits for a slot: a full queue means
/// the fallback answer, not a longer stall.
const QUEUE: usize = 8;

pub(crate) struct Bridge {
    tx: Mutex<SyncSender<Request>>,
}

struct Request {
    text: String,
    reply: SyncSender<Result<Vec<f32>, EmbedError>>,
}

impl Bridge {
    /// Starts the worker. `None` when the thread cannot be spawned;
    /// the ranker then answers every query with the keyword ranker,
    /// which is the same thing it does on a timeout.
    pub(crate) fn spawn(
        provider: Arc<dyn EmbeddingProvider>,
        id: ModelId,
        cache: Arc<Mutex<QueryCache>>,
        failures: Arc<Failures>,
    ) -> Option<Self> {
        let (tx, rx) = mpsc::sync_channel::<Request>(QUEUE);
        std::thread::Builder::new()
            .name("rhema-embed-query".to_owned())
            .spawn(move || {
                let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                else {
                    return;
                };
                while let Ok(request) = rx.recv() {
                    let result = runtime
                        .block_on(
                            provider.embed(EmbedRole::Query, std::slice::from_ref(&request.text)),
                        )
                        .and_then(|vectors| one_vector(&id, vectors));
                    match &result {
                        Ok(vector) => {
                            cache
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner)
                                .put(crate::hash_key(&request.text), vector.clone());
                            failures.clear();
                        }
                        Err(error) => failures.record(error.clone()),
                    }
                    let _ = request.reply.send(result);
                }
            })
            .ok()
            .map(|_| Self { tx: Mutex::new(tx) })
    }

    /// Sends `text` and waits at most `budget`. `None` means the queue
    /// was full or the answer did not arrive in time; either way the
    /// caller falls back.
    pub(crate) fn ask(
        &self,
        text: String,
        budget: Duration,
    ) -> Option<Result<Vec<f32>, EmbedError>> {
        let (reply, answer) = mpsc::sync_channel(1);
        self.tx
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .try_send(Request { text, reply })
            .ok()?;
        answer.recv_timeout(budget).ok()
    }
}

fn one_vector(id: &ModelId, mut vectors: Vec<Vec<f32>>) -> Result<Vec<f32>, EmbedError> {
    if vectors.len() != 1 {
        return Err(EmbedError::Count {
            asked: 1,
            returned: vectors.len(),
        });
    }
    let vector = vectors.remove(0);
    EmbedError::check_batch(id, 1, std::slice::from_ref(&vector))?;
    Ok(vector)
}
