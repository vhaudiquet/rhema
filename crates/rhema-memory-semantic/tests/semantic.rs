//! Semantic recall end to end over the file store: the contract the
//! store keeps, the ranking the vectors change, and the fallbacks.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use rhema_embedding::{EmbedError, EmbedRole, EmbeddingProvider, MockEmbedder, ModelId};
use rhema_memory::{FileMemoryStore, MemoryDraft, MemoryQuery, MemoryRecord, MemoryStore, Scope};
use rhema_memory_semantic::{IndexStatus, SemanticConfig, SemanticError, SemanticRanker};
use tempfile::TempDir;

/// A provider that knows two topics: house words and git words. Unlike
/// the mock, it can say that "apartment" and "house" mean the same
/// thing, which is the one thing a token hash cannot show.
struct ScriptEmbedder;

const HOUSE: [&str; 3] = ["house", "apartment", "toulouse"];
const GIT: [&str; 3] = ["git", "github", "account"];

impl ScriptEmbedder {
    fn vector(text: &str) -> Vec<f32> {
        let mut vector = vec![0.0f32; 2];
        for word in text.to_lowercase().split(|c: char| !c.is_alphanumeric()) {
            if HOUSE.contains(&word) {
                vector[0] += 1.0;
            }
            if GIT.contains(&word) {
                vector[1] += 1.0;
            }
        }
        let norm = (vector[0] * vector[0] + vector[1] * vector[1]).sqrt();
        if norm > 0.0 {
            vector[0] /= norm;
            vector[1] /= norm;
        }
        vector
    }
}

#[async_trait]
impl EmbeddingProvider for ScriptEmbedder {
    fn id(&self) -> ModelId {
        ModelId::new("test", "script", 2, "1")
    }

    async fn embed(&self, _role: EmbedRole, batch: &[String]) -> Result<Vec<Vec<f32>>, EmbedError> {
        let vectors: Vec<Vec<f32>> = batch.iter().map(|text| Self::vector(text)).collect();
        EmbedError::check_batch(&self.id(), batch.len(), &vectors)?;
        Ok(vectors)
    }
}

/// The mock, delayed, for the late-query test.
struct SlowEmbedder {
    delay: Duration,
}

#[async_trait]
impl EmbeddingProvider for SlowEmbedder {
    fn id(&self) -> ModelId {
        ModelId::new("test", "slow", 2, "1")
    }

    async fn embed(&self, role: EmbedRole, batch: &[String]) -> Result<Vec<Vec<f32>>, EmbedError> {
        std::thread::sleep(self.delay);
        ScriptEmbedder.embed(role, batch).await
    }
}

async fn warm(ranker: &SemanticRanker, provider: &dyn EmbeddingProvider) {
    let pending = ranker.pending();
    for chunk in pending.chunks(8) {
        let texts: Vec<String> = chunk.iter().map(|(_, text)| text.clone()).collect();
        let vectors = provider
            .embed(EmbedRole::Document, &texts)
            .await
            .expect("the warm batch");
        let batch = chunk
            .iter()
            .map(|(id, _)| id.clone())
            .zip(vectors)
            .collect();
        assert_eq!(ranker.ingest(batch).unwrap(), chunk.len());
    }
}

fn open(
    dir: &TempDir,
    provider: Arc<dyn EmbeddingProvider>,
) -> (Arc<SemanticRanker>, FileMemoryStore) {
    let ranker = SemanticRanker::open(provider, dir.path().join("index")).unwrap();
    let store = FileMemoryStore::new(dir.path().join("records"))
        .unwrap()
        .with_ranker(Box::new(Arc::clone(&ranker)));
    (ranker, store)
}

fn ids(records: &[MemoryRecord]) -> Vec<String> {
    records.iter().map(|record| record.id.clone()).collect()
}

#[tokio::test]
async fn a_record_id_finds_the_record_its_body_cannot() {
    let dir = TempDir::new().unwrap();
    let provider: Arc<ScriptEmbedder> = Arc::new(ScriptEmbedder);
    let (ranker, store) = open(&dir, provider.clone());
    let target = store
        .put(MemoryDraft::new(Scope::Global, "the deploy note"))
        .unwrap();
    store
        .put(MemoryDraft::new(Scope::Global, "the git account"))
        .unwrap();
    ranker.refresh(&store).unwrap();
    warm(&ranker, &*provider).await;

    // No word of the body relates to the query, and a cosine over the id
    // is noise. The exact id is the only signal, and it must be enough.
    let found = store.search_ranked(MemoryQuery::new(&target.id)).unwrap();
    assert_eq!(found.mode, rhema_memory::RankMode::Semantic);
    assert_eq!(found.records[0].record.id, target.id);
}

#[tokio::test]
async fn a_warm_index_finds_a_record_with_no_shared_word() {
    let dir = TempDir::new().unwrap();
    let provider: Arc<ScriptEmbedder> = Arc::new(ScriptEmbedder);
    let (ranker, store) = open(&dir, provider.clone());
    let house = store
        .put(MemoryDraft::new(
            Scope::Global,
            "already bought the house in Toulouse",
        ))
        .unwrap();
    store
        .put(MemoryDraft::new(
            Scope::Global,
            "the git account pushes to github",
        ))
        .unwrap();

    ranker.refresh(&store).unwrap();
    assert_eq!(ranker.pending().len(), 2);
    assert!(
        store
            .search(MemoryQuery::new("apartment"))
            .unwrap()
            .is_empty(),
        "the keyword ranker has nothing to match"
    );

    warm(&ranker, &*provider).await;
    assert_eq!(ranker.status(), IndexStatus::Warm { total: 2 });
    assert_eq!(
        ids(&store.search(MemoryQuery::new("apartment")).unwrap()),
        [house.id]
    );
}

#[tokio::test]
async fn warm_once_embeds_a_batch_and_stops() {
    let dir = TempDir::new().unwrap();
    let provider: Arc<ScriptEmbedder> = Arc::new(ScriptEmbedder);
    let (ranker, store) = open(&dir, provider.clone());
    let house = store
        .put(MemoryDraft::new(
            Scope::Global,
            "already bought the house in Toulouse",
        ))
        .unwrap();
    store
        .put(MemoryDraft::new(Scope::Global, "the git account"))
        .unwrap();
    ranker.refresh(&store).unwrap();
    assert_eq!(ranker.warm_once(1).await.unwrap(), 1, "one at a time");
    assert!(!ranker.is_warm());
    assert_eq!(ranker.warm_once(8).await.unwrap(), 1, "the rest");
    assert!(ranker.is_warm());
    assert_eq!(ranker.warm_once(8).await.unwrap(), 0, "nothing left");
    assert_eq!(
        ids(&store.search(MemoryQuery::new("apartment")).unwrap()),
        [house.id]
    );
}

#[tokio::test]
async fn the_store_still_decides_what_is_visible() {
    let dir = TempDir::new().unwrap();
    let provider: Arc<ScriptEmbedder> = Arc::new(ScriptEmbedder);
    let (ranker, store) = open(&dir, provider.clone());
    let live = store
        .put(MemoryDraft::new(Scope::Global, "the house in Toulouse"))
        .unwrap();
    let retracted = store
        .put(MemoryDraft::new(Scope::Global, "the house was sold"))
        .unwrap();
    store.retract(&retracted.id, "sold").unwrap();
    let old = store
        .put(MemoryDraft::new(
            Scope::Global,
            "the house before the renovation",
        ))
        .unwrap();
    let new = store
        .put(MemoryDraft::new(
            Scope::Global,
            "the house after the renovation",
        ))
        .unwrap();
    store.supersede(&old.id, &new.id).unwrap();
    let elsewhere = store
        .put(MemoryDraft::new(
            Scope::Workspace(PathBuf::from("/elsewhere")),
            "the house is the office",
        ))
        .unwrap();

    ranker.refresh(&store).unwrap();
    warm(&ranker, &*provider).await;

    let global = || MemoryQuery::new("apartment").with_scopes([Scope::Global]);
    let found = ids(&store.search(global()).unwrap());
    assert_eq!(found.len(), 2, "{found:?}");
    assert!(found.contains(&live.id));
    assert!(found.contains(&new.id));
    assert!(!found.contains(&retracted.id), "a retraction never answers");
    assert!(!found.contains(&old.id), "a superseded record is hidden");
    assert!(
        !found.contains(&elsewhere.id),
        "another scope never answers"
    );

    let widened = ids(&store.search(global().include_superseded()).unwrap());
    assert_eq!(widened.len(), 4, "{widened:?}");
    let live_set = [live.id.clone(), new.id.clone()];
    assert!(widened[..2].iter().all(|id| live_set.contains(id)));
    assert!(widened[2..].contains(&old.id));
    assert!(
        widened[2..].contains(&retracted.id),
        "dead ranks below live"
    );
}

#[tokio::test]
async fn a_supersede_does_not_re_embed_the_body() {
    let dir = TempDir::new().unwrap();
    let provider: Arc<MockEmbedder> = Arc::new(MockEmbedder::new(8));
    let (ranker, store) = open(&dir, provider.clone());
    let record = store
        .put(MemoryDraft::new(Scope::Global, "the house in Toulouse"))
        .unwrap();
    let replacement = store
        .put(MemoryDraft::new(Scope::Global, "the apartment in Toulouse"))
        .unwrap();
    ranker.refresh(&store).unwrap();
    warm(&ranker, &*provider).await;

    store.supersede(&record.id, &replacement.id).unwrap();
    ranker.refresh(&store).unwrap();
    assert!(
        ranker.pending().is_empty(),
        "the status moved updated_at, the text did not change"
    );
}

#[tokio::test]
async fn an_edit_queues_only_the_edited_record() {
    let dir = TempDir::new().unwrap();
    let provider: Arc<MockEmbedder> = Arc::new(MockEmbedder::new(8));
    let (ranker, store) = open(&dir, provider.clone());
    let edited = store
        .put(MemoryDraft::new(Scope::Global, "the house is old"))
        .unwrap();
    store
        .put(MemoryDraft::new(Scope::Global, "the garden is green"))
        .unwrap();
    ranker.refresh(&store).unwrap();
    warm(&ranker, &*provider).await;

    store
        .put(MemoryDraft::new(Scope::Global, "the apartment is new").with_id(edited.id.clone()))
        .unwrap();
    ranker.refresh(&store).unwrap();
    assert_eq!(
        ranker.pending(),
        [(edited.id, "the apartment is new".to_owned())]
    );
    assert_eq!(ranker.status(), IndexStatus::Warming { ready: 1, total: 2 });
}

#[tokio::test]
async fn the_limit_is_the_callers() {
    let dir = TempDir::new().unwrap();
    let provider: Arc<ScriptEmbedder> = Arc::new(ScriptEmbedder);
    let (ranker, store) = open(&dir, provider.clone());
    for body in [
        "the house in Toulouse",
        "the apartment downtown",
        "the house by the river",
        "the apartment near work",
        "the house on the hill",
    ] {
        store.put(MemoryDraft::new(Scope::Global, body)).unwrap();
    }
    ranker.refresh(&store).unwrap();
    warm(&ranker, &*provider).await;
    assert_eq!(
        store
            .search(MemoryQuery::new("apartment").with_limit(2))
            .unwrap()
            .len(),
        2
    );
}

#[tokio::test]
async fn an_empty_query_is_recent_and_costs_no_call() {
    let dir = TempDir::new().unwrap();
    let provider: Arc<MockEmbedder> = Arc::new(MockEmbedder::new(8));
    let (ranker, store) = open(&dir, provider.clone());
    store.put(MemoryDraft::new(Scope::Global, "one")).unwrap();
    std::thread::sleep(Duration::from_millis(2));
    let newer = store.put(MemoryDraft::new(Scope::Global, "two")).unwrap();
    ranker.refresh(&store).unwrap();

    let found = store.search(MemoryQuery::new("")).unwrap();
    assert_eq!(found[0].id, newer.id);
    assert_eq!(provider.calls(), 0, "an empty query is not embedded");
}

#[tokio::test]
async fn a_failing_provider_falls_back_and_cools_down() {
    let dir = TempDir::new().unwrap();
    let provider: Arc<MockEmbedder> = Arc::new(MockEmbedder::failing(8, EmbedError::Timeout));
    let (ranker, store) = open(&dir, provider.clone());
    let record = store
        .put(MemoryDraft::new(Scope::Global, "the house in Toulouse"))
        .unwrap();
    ranker.refresh(&store).unwrap();

    let first = ids(&store.search(MemoryQuery::new("house")).unwrap());
    assert_eq!(first.len(), 1, "keyword still answers");
    assert_eq!(first[0], record.id);
    assert_eq!(provider.calls(), 1);
    let second = ids(&store.search(MemoryQuery::new("house")).unwrap());
    assert_eq!(second, [record.id]);
    assert_eq!(
        provider.calls(),
        1,
        "the cooldown keeps a dead endpoint from being paid twice"
    );
}

#[tokio::test]
async fn a_late_query_vector_answers_the_next_search() {
    let dir = TempDir::new().unwrap();
    let provider: Arc<SlowEmbedder> = Arc::new(SlowEmbedder {
        delay: Duration::from_millis(200),
    });
    let config = SemanticConfig {
        query_budget: Duration::from_millis(20),
        ..SemanticConfig::default()
    };
    let ranker =
        SemanticRanker::open_with(provider.clone(), dir.path().join("index"), config).unwrap();
    let store = FileMemoryStore::new(dir.path().join("records"))
        .unwrap()
        .with_ranker(Box::new(Arc::clone(&ranker)));
    let record = store
        .put(MemoryDraft::new(Scope::Global, "the house in Toulouse"))
        .unwrap();
    ranker.refresh(&store).unwrap();
    warm(&ranker, &*provider).await;

    // The query vector misses its 20 ms budget, so the first answer is
    // the keyword one; the worker finishes and caches it anyway.
    assert!(
        store
            .search(MemoryQuery::new("apartment"))
            .unwrap()
            .is_empty(),
        "the first call falls back before the vector lands"
    );
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(
        ids(&store.search(MemoryQuery::new("apartment")).unwrap()),
        [record.id],
        "the cached vector answers the next identical query"
    );
}

#[tokio::test]
async fn the_index_survives_a_reopen() {
    let dir = TempDir::new().unwrap();
    let provider: Arc<MockEmbedder> = Arc::new(MockEmbedder::new(16));
    let (ranker, store) = open(&dir, provider.clone());
    let record = store
        .put(MemoryDraft::new(Scope::Global, "the house in Toulouse"))
        .unwrap();
    ranker.refresh(&store).unwrap();
    warm(&ranker, &*provider).await;
    let file = dir
        .path()
        .join("index")
        .join(format!("{}.bin", ranker.model_id().key()));
    assert!(file.exists(), "the index is a sidecar file");
    drop(store);
    drop(ranker);

    let reopened =
        SemanticRanker::open(Arc::new(MockEmbedder::new(16)), dir.path().join("index")).unwrap();
    let store = FileMemoryStore::new(dir.path().join("records"))
        .unwrap()
        .with_ranker(Box::new(Arc::clone(&reopened)));
    reopened.refresh(&store).unwrap();
    assert!(reopened.pending().is_empty(), "the vectors came back");
    assert_eq!(reopened.status(), IndexStatus::Warm { total: 1 });
    assert_eq!(
        ids(&store.search(MemoryQuery::new("house")).unwrap()),
        [record.id]
    );
}

#[tokio::test]
async fn a_wrong_dimension_is_refused_before_it_is_stored() {
    let dir = TempDir::new().unwrap();
    let provider: Arc<MockEmbedder> = Arc::new(MockEmbedder::new(8));
    let (ranker, store) = open(&dir, provider.clone());
    store
        .put(MemoryDraft::new(Scope::Global, "the house in Toulouse"))
        .unwrap();
    ranker.refresh(&store).unwrap();
    let (id, _) = ranker.pending().into_iter().next().unwrap();
    let error = ranker.ingest(vec![(id, vec![0.0; 4])]).unwrap_err();
    match error {
        SemanticError::Dim { expected, got } => assert_eq!((expected, got), (8, 4)),
        other => panic!("expected a dimension error, got {other}"),
    }
}

#[test]
fn a_corrupt_index_is_an_error_not_a_silent_rebuild() {
    let dir = TempDir::new().unwrap();
    let index = dir.path().join("index");
    std::fs::create_dir_all(&index).unwrap();
    let key = MockEmbedder::new(8).id().key();
    std::fs::write(index.join(format!("{key}.bin")), b"not an index").unwrap();
    let error = match SemanticRanker::open(Arc::new(MockEmbedder::new(8)), &index) {
        Ok(_) => panic!("a corrupt index must not open"),
        Err(error) => error,
    };
    assert!(matches!(error, SemanticError::Io(_)));
}
