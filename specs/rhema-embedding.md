# rhema-embedding, vectors as a provider family

> **Status:** draft, 2026-12-02. The three crates, the claw's routes,
> warm task, runtime swap, and the settings card are in.
> **Grounding:** `specs/rhema-memory.md` §3.1 and §4 (the `Ranker` seam
> this fills), SPEC.md §1 (a new family needs a second consumer), and the
> `rhema-provider-*`, `rhema-websearch-*`, and `rhema-session-store-*`
> shape: one trait crate, one crate per dialect or backend.
> **One-line promise:** one trait, one adapter per API dialect, and a
> memory crate that names a ranking policy, not a vendor.

---

## 0. Scope

Four crates, in dependency order.

**In v1:**

- **`rhema-embedding`**: `EmbeddingProvider`, `ModelId`, `EmbedRole`,
  `EmbedError`, and `MockEmbedder` behind a `mock` feature. No HTTP, no
  memory types, no credentials.
- **`rhema-embedding-openai`**: the OpenAI request shape. It covers the
  opencode gateway, OpenAI, Mistral, llama.cpp, TEI, vLLM, and LM Studio,
  because all of them answer `POST {base}/embeddings` with
  `{model, input: [...]}`. `reqwest` sits behind a `native` feature, the
  `rhema-websearch` shape, and the tests run against an in-process
  wiremock.
- **`rhema-memory-semantic`**: the sidecar index and `SemanticRanker`,
  which implements `rhema_memory::Ranker`, plus the query bridge and the
  warm API. It depends on `rhema-memory` and `rhema-embedding`, never on
  an adapter.
- **`rhema-claw`**: the credentials, the embeddings settings, the test
  route, the warm job, and the status card. The only crate that knows
  both a vendor and a memory store.

**OUT of v1**, each with the reason:

- ❌ **`rhema-embedding-registry`.** The provider registry exists because
  instances are many and several call sites consult it. Embeddings are
  one global choice with one construction site, so a `match` in the claw
  is the right amount of code until a second consumer appears.
- ❌ **A storage crate for the index.** §2, and the answer to "why not
  `rhema-session-store`".
- ❌ **Chunking.** One record is one vector, composed from body, tags, and
  subject. A body past the model window makes the adapter reject that
  batch, and the warm job reports the id instead of indexing half a
  record.
- ❌ **Google, Cohere, and Voyage adapters.** The three backends the
  memory spec lists are OpenAI-shaped. A dialect gets a crate when
  someone picks a model from it, not before.
- ❌ **An ANN index (HNSW and friends).** §6 explains the arithmetic:
  a full scan is cheaper at this size.
- ❌ **Rerankers, multi-vector models, chunk-level memory.**
- ❌ **Vectors for transcripts or any other corpus.** The index exists
  for memory records.

---

## 1. The trait

```rust
pub enum EmbedRole {
    Query,
    Document,
}

pub struct ModelId {
    pub provider: String,
    pub model: String,
    pub dim: usize,
    /// Short hash of every config field that changes the output.
    pub revision: String,
}

pub trait EmbeddingProvider: Send + Sync {
    fn id(&self) -> ModelId;
    async fn embed(
        &self,
        role: EmbedRole,
        batch: &[String],
    ) -> Result<Vec<Vec<f32>>, EmbedError>;
}
```

The role is load-bearing, not decoration. Retrieval models are trained
with different instructions on each side, and the APIs expose it:

| dialect | endpoint | role field |
|---|---|---|
| OpenAI and every OpenAI-shaped server | `POST /v1/embeddings` | none |
| Cohere | `POST /v2/embed` | `input_type: search_query \| search_document` |
| Voyage | `POST /v1/embeddings` | `input_type: query \| document` |
| Gemini | `:batchEmbedContents` | `taskType: RETRIEVAL_QUERY \| RETRIEVAL_DOCUMENT` |
| local e5, nomic | any HTTP server | `query: ` / `passage: ` prefixes |

Without the role, the Cohere, Voyage, and Gemini adapters would have to
guess which side a batch is on, and a local e5 model would silently
retrieve worse than it can. An OpenAI adapter ignores the field.

`revision` keeps a config change from corrupting an index. Two configs
that produce different vectors, say a changed prefix or a different
`dimensions`, must not share a file just because provider, model, and
dim agree. The adapter computes the hash over the fields that affect the
output, and the index filename carries it.

`dim` lives in the id, so an embedder cannot read an index built by
another model. There is no separate `dim()` method, and no `max_tokens()`:
the batch size is the warm job's business.

The trait is async because every network seam in this tree is
(`ModelProvider`, `WebSearchProvider`). The bridge back to the
synchronous ranker is in §4.

---

## 2. Where the vectors live

One file per model, under the memory root:

```
<memory_root>/index/<provider>-<model>-<dim>-<revision>.bin
```

`FileMemoryStore` scans the root for `.md` files, so a subdirectory is
inert to it and a memory tree stays one directory to copy.

```
header:  magic "RMEMIDX1", dim u32, model id length + bytes, entry count
entries: id length + bytes, updated_at u64, blake3(body|tags|subject) 32B,
         f32[dim]
```

Entries are sorted by id, so two runs that ingest the same records write
the same bytes. The file is written through a `.tmp` sibling, `0600`,
`sync_all`, rename, the same discipline as a record file.

At 70 records and 1024 dims the file is 280 KB. Load it whole into a map
on first use. `f32` until a store passes 10^4 records; `f16` is a later
flag, not a format.

**Staleness.** `observe(records)` walks the raw set and compares
`(id, updated_at)` against the entry. `updated_at` moves on `put`, the
only operation that can change body or tags, and also on supersede and
retract, which change status only. When it moved, the ranker re-hashes
the text and enqueues the id only if the hash changed; a supersede
therefore costs one hash, not one embedding. `verify` moves neither
stamp, so a re-confirmation costs nothing.

**Rebuildability.** The index is derived. Delete it and the warm job
rebuilds it from the records. It is not backed up, not merged, and not a
second source of truth, which is the whole reason it does not belong in
the session store.

---

## 3. Crates and dependency rules

```
                    rhema-core
                        ▲
                        │
                  rhema-memory ───────────────┐
                        ▲                     │
                        │                     │
           rhema-memory-semantic              │
              ▲              ▲                │
              │              └───────┐        │
              │                      │        │
              │               rhema-embedding │
              │                      ▲        │
              │                      │        │
              │            rhema-embedding-openai
              │                      ▲        │
              └──────────┬───────────┴────────┘
                         │
                     rhema-claw
```

| crate | depends on |
|---|---|
| `rhema-memory` | `rhema-core`, `serde`, `serde_json`, `thiserror` |
| `rhema-embedding` | `async-trait`, `thiserror`, `serde` |
| `rhema-embedding-openai` | `rhema-embedding`, `reqwest` (feature `native`) |
| `rhema-memory-semantic` | `rhema-memory`, `rhema-embedding`, `tokio` (`rt`, `time`), `blake3` |
| `rhema-claw` | `rhema-memory`, `rhema-memory-semantic`, one adapter |

Three rules follow from the picture:

1. An adapter never depends on a memory crate. It does not know records
   exist.
2. `rhema-memory-semantic` never depends on an adapter. It holds
   `Arc<dyn EmbeddingProvider>`.
3. Credentials exist only in the claw. An adapter takes a base URL, a
   key, and a model.

The memory crate also stays free of float and vector code. `Ranker` is
the only thing it grows, and `rhema-memory-semantic` is the only crate
that implements it.

---

## 4. The sync bridge

`Ranker::rank` is synchronous because `MemoryStore::search` is
synchronous, and that is deliberate: a store search reads local files.
`EmbeddingProvider` is asynchronous like every other network seam. The
two meet in one place, inside `rhema-memory-semantic`.

The ranker owns a dedicated thread with a current-thread tokio runtime,
a bounded request channel, and a query cache. `rank` sends the query
text and waits at most `query_budget_ms` (default 1000). One gateway
measured 367 and 399 ms at p50, so a 250 ms deadline fell back on every
cold first call of a session; 1000 clears that with room for a slow
day. Three outcomes:

- the vector arrives in time: score by cosine;
- it does not: return the keyword ranker's order for this call, and let
  the worker write the vector into the cache when it lands, so the next
  identical query is semantic;
- the provider errors: cache the failure for `error_ttl_s` (default 30)
  and use the keyword ranker, so a dead endpoint is paid once, not on
  every search.

Ahead of the score sits one exact rule: a query that is a record id, or
a token that appears in exactly one visible record, puts that record
first whatever its cosine. An identifier has no topic, so its vector is
noise, and the id is not in `embed_text` (body, tags, subject), which
makes an id query otherwise impossible. The rule fires only when the
hit is unique, so a record sharing no word with the query still wins on
meaning; that is why this is not the lexical fusion §6 rejects.

The fallback is never silent: `Ranking` carries the mode, and the tool
reply opens with the ranker that answered and why it fell back.

An empty query never embeds. `find_conflicts` and the review sweep pass
empty text and must not pay for a vector.

The alternative was a synchronous `EmbeddingProvider` trait with
blocking adapters. It removes the thread, but every adapter then carries
a blocking HTTP client, the settings test route needs `spawn_blocking`,
and the family diverges from every other network seam. The bridge keeps
that cost in one file and gives searches a hard deadline, so it wins.

---

## 5. Warm, status, and the settings card

```rust
impl SemanticRanker {
    /// Ids whose vector is missing or stale, with the text to embed.
    pub fn pending(&self) -> Vec<(String, String)>;
    /// Validate, normalize, persist. Returns how many were stored.
    pub fn ingest(&self, batch: Vec<(String, Vec<f32>)>) -> Result<usize, SemanticError>;
    pub async fn warm_once(&self, batch: usize) -> Result<usize, SemanticError>;
    pub fn status(&self) -> IndexStatus;
}
```

`warm_once` is the whole warm step in one call: take the first pending
batch, embed it as documents, store the vectors, and drop the ones whose
record changed while the call was in flight. The caller loops it until
it returns zero; the claw does not touch `pending` or `ingest` itself.

`pending` builds the text through one exported `embed_text(&MemoryRecord)`
so the warm job cannot compose a different string than the ranker
hashes. `ingest` validates the dim against `ModelId`, normalizes to unit
length, drops ids that no longer exist, and writes the file once per
batch. A crash loses the batch in flight, not the run: the next warm
resumes from the file.

The claw owns the loop, in a task, never in a search:

```
while warm_once(64).await? > 0 {}
```

Boot starts it once and every tick asks again, so a record saved
mid-session is observed and embedded by the next pass; the keyword
order covers the window in between. The tick is the only trigger, not
a search: embedding a batch is seconds of I/O, and a turn should not
wait for it.

`IndexStatus` is `Warming { ready, total }` or `Warm { total }`.
"Off" is the claw's own state when no backend is configured, so the
ranker does not model it. The settings card reads the status, the
settings route reports it, and `memory_search` reports the mode in one
line when it is not warm.

---

## 6. Ranking

Cosine over unit vectors. The candidates are already the visible set, so
validity, status, freshness, scope, and tags are applied before the
ranker sees anything. Truncate to `limit`, dead below live, ties by
`updated_at` then id, exactly the keyword ranker's tail.

No keyword fusion by default. A record with none of the query's words is
supposed to win; that is the point. A candidate whose cosine is zero or
negative does not answer: orthogonal vectors are not a match, and
without that rule unrelated records fill the limit on every query. A
tag-presence nudge (`+0.01` per matched tag, capped at `0.02`) sits
behind a constant, off until the measurement says it helps.

If any candidate lacks a current vector, the ranker returns the keyword
result for the whole set. Mixing cosine and keyword scores across
records is how a half-warm index produces nonsense.

A full scan is the right index at this size: 10^4 records at 1024 dims is
40 MB and one pass of dot products, well under the query budget on any
machine that can run the model. Revisit when a store passes 10^4 records
or the file passes 100 MB.

---

## 7. Tests

`MockEmbedder` (feature `mock`, the `MockProvider` precedent) maps tokens
to dimensions with a fixed hash and normalizes. It is deterministic
across platforms and needs no network.

`run_all` is not the right suite here. Its search tests assume keyword
candidacy: a query for a rare token must return exactly the records that
contain it. Semantic recall returns a record that shares no word on
purpose, so replaying `run_all` would assert the behaviour this ranker
exists to change.

The suite this crate ships instead asserts the guarantees that survive a
candidacy change: a retracted record never answers; a superseded record
is hidden by default and comes back widened, below the live ones; the
scope and tag filters still hold; `limit` is the caller's; an empty
query is recent and costs no provider call; and a record with no shared
word answers once warm. `run_all` remains the keyword stores' contract,
and the two move together if visibility ever changes.

Unit tests: a stale `updated_at` re-embeds only the changed id, a dim
mismatch refuses the index, a revision change starts a new file, a late
query vector is used by the next call, an empty query never calls the
provider.

---

## 8. Open questions

1. Does the opencode gateway proxy `POST {base}/embeddings` for every
   model in the list, or only some? The settings test route answers it,
   and the answer decides whether opencode is the default backend or
   just one option.
2. `bge-m3` needs no prefixes; e5 and nomic do. `revision` keeps a
   config change safe, but the settings card has to show the prefixes,
   or a local model underperforms with no visible cause.
3. Closed by measurement: the six-query rerun's residual is not only
   synonymy. Exact-token recall is missing on its own (a bare identifier
   carries no topic), which the exact rule above answers without fusing
   scores. §6 waits.
4. Index format versioning: `RMEMIDX1` is enough while one code path
   writes it. A second writer (another process on the memory root) needs
   a lock or a generation number.

---

## 9. Sequencing

1. ✅ `rhema-embedding` and `MockEmbedder`. No network, no memory types.
2. ✅ `rhema-memory-semantic`: the index, the ranker, the bridge, and the
   visibility suite above, driving `MockEmbedder` and a scripted
   synonym provider.
3. ✅ `rhema-embedding-openai` with a wiremock test. Still open: one live
   call against the opencode gateway, which answers §8.1.
4. ✅ The claw: the settings table, the three routes, the warm task, the
   runtime swap, and the settings card. The card does not show role
   prefixes yet, so §8.2 stays open for local models that need them.
5. ✅ Live on the OpenCode gateway with `text-embedding-3-small` (dim
   1536): 88 records, 6.2 KB each. A semantic search through the
   daemon's own store found the record that shares no word with the
   query.
6. ✅ The query budget became a setting (`embeddings.query_budget_ms`,
   default 1000). A 250 ms deadline lost to a 367 ms p50 on the first
   cold call and answered in keyword order without saying so, which
   produced a single stale record at limit 1. The tool reply now opens
   with the ranker that answered (`ranked by vectors`, or
   `ranked by keywords (the query embedding did not arrive in time)`)
   and every record carries `rel`, a cosine under vectors and the
   matched-term fraction under keywords.
7. The tool description now describes meaning search instead of BM25,
   and the exact rule its second clause claims is implemented.
8. Next: a benchmark route over a fixture query set (rank, score, mode,
   latency), then multi-vector records (subject + tags + first line,
   bodies chunked at paragraph boundaries, max-pooled, with the chunker
   revision inside the index key), then the keyword leg merged in for
   exact identifiers, then episodes and the idle session reset, the
   half of the recall spec that makes a morning feel like the same
   session.
