//! The visibility rules and the ranking policies over them: keyword
//! coverage weighted by rarity, then recency, with a semantic ranker
//! able to replace the scoring without touching a signature.
//!
//! The split is deliberate. `visible` applies the contract every
//! consumer relies on: the validity window, the status rule, freshness,
//! scope, tags. [`Ranker`] only decides which of those records answer and
//! in what order. [`crate::MemoryStore::search`] promises
//! ranked-best-first and nothing about the method, so a ranker swap must
//! never change visibility; it may change candidacy, which is the whole
//! point of a semantic one: a record with none of the query's words is
//! exactly what it exists to find.

use std::sync::Arc;

use crate::record::{MemoryRecord, Scope, normalize_tags};

/// `search` returns at most this many records; [`MemoryQuery::with_limit`]
/// clamps to it.
pub const SEARCH_LIMIT: u32 = 8;

/// Function words the keyword ranker drops before scoring, so a
/// natural-language query is scored on what it is about. English only,
/// and deliberately short: the list exists to keep "did", "the" and "yet"
/// from vetoing a query, not to be a linguistics project. A query made
/// only of these words is treated as empty, most recent first.
pub const STOPWORDS: &[&str] = &[
    "a", "about", "after", "all", "also", "an", "and", "any", "are", "as", "at", "be", "been",
    "before", "but", "by", "can", "could", "did", "do", "does", "for", "from", "had", "has",
    "have", "he", "her", "here", "him", "his", "how", "i", "if", "in", "into", "is", "it", "its",
    "just", "me", "more", "my", "no", "not", "of", "on", "or", "our", "should", "so", "some",
    "than", "that", "the", "their", "them", "then", "there", "these", "they", "this", "to", "up",
    "us", "was", "we", "were", "what", "when", "where", "which", "who", "why", "will", "with",
    "would", "yet", "you", "your",
];

/// What to look for. An empty `text` means "recent"; empty `scopes` means
/// every scope; every `tags` entry must match.
///
/// Visibility defaults to the rules a consumer almost always wants: only
/// records that are active and inside their validity window, at now or at
/// `as_of`. [`MemoryQuery::include_superseded`] widens the status rule;
/// [`MemoryQuery::fresh_only`] narrows it to unexpired decay intervals.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemoryQuery {
    /// Keywords, matched case-insensitively against bodies and tags. A
    /// record answers when it contains at least one term, and each term
    /// is weighted by how rare it is among the records the query can
    /// see. [`STOPWORDS`] are dropped first, so a natural-language query
    /// is scored on its content words. Empty, or made only of those
    /// words, matches everything, most recent first.
    pub text: String,
    /// The scopes to search; empty means all of them.
    pub scopes: Vec<Scope>,
    /// Tags the record must carry, all of them (normalized like stored
    /// tags).
    pub tags: Vec<String>,
    /// Result cap, clamped to [`SEARCH_LIMIT`].
    pub limit: u32,
    /// The instant to search *as of*, in millis, retrieval as a pure
    /// function of (query, t), the debugging/replay primitive. `None`
    /// means now.
    pub as_of: Option<u64>,
    /// Whether superseded and retracted records may answer. They rank
    /// below any active record regardless.
    pub include_superseded: bool,
    /// Whether records past their decay interval are dropped.
    pub fresh_only: bool,
}

impl MemoryQuery {
    /// A query for `text` over every scope, no tag filter, at the default
    /// limit.
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            scopes: Vec::new(),
            tags: Vec::new(),
            limit: SEARCH_LIMIT,
            as_of: None,
            include_superseded: false,
            fresh_only: false,
        }
    }

    /// Restricts the search to `scopes`; empty restores every scope.
    pub fn with_scopes(mut self, scopes: impl IntoIterator<Item = Scope>) -> Self {
        self.scopes.extend(scopes);
        self
    }

    /// Requires every tag.
    pub fn with_tags(mut self, tags: impl IntoIterator<Item = impl Into<String>>) -> Self {
        let tags: Vec<String> = tags.into_iter().map(Into::into).collect();
        self.tags = normalize_tags(&tags);
        self
    }

    /// Caps the result count, clamped to [`SEARCH_LIMIT`].
    pub fn with_limit(mut self, limit: u32) -> Self {
        self.limit = limit.min(SEARCH_LIMIT);
        self
    }

    /// Searches as of `at` instead of now: what would this query have
    /// returned then?
    pub fn as_of(mut self, at: u64) -> Self {
        self.as_of = Some(at);
        self
    }

    /// Lets superseded and retracted records answer; they still rank
    /// below any active record.
    pub fn include_superseded(mut self) -> Self {
        self.include_superseded = true;
        self
    }

    /// Drops records whose decay interval has lapsed.
    pub fn fresh_only(mut self) -> Self {
        self.fresh_only = true;
        self
    }
}

impl MemoryRecord {
    /// The validity window half of visibility, without the status rule:
    /// the record existed at `t`, had started to hold, and its horizon
    /// had not passed.
    fn in_window(&self, t: u64) -> bool {
        self.created_at <= t
            && self.valid_from <= t
            && self.valid_until.is_none_or(|until| until > t)
    }
}

/// The records the query may see: the validity window at the effective
/// instant, the status rule, the freshness rule, then the scope and tag
/// filters. This is the contract a ranker inherits and must not widen;
/// which of these records answer, and in what order, is the ranker's
/// business alone.
pub(crate) fn visible(
    records: Vec<MemoryRecord>,
    query: &MemoryQuery,
    now: u64,
) -> Vec<MemoryRecord> {
    let t = query.as_of.unwrap_or(now);
    records
        .into_iter()
        // The window rule always holds; the status rule is the part
        // `include_superseded` widens.
        .filter(|record| {
            record.in_window(t) && (query.include_superseded || record.is_active_at(t))
        })
        .filter(|record| !query.fresh_only || !record.is_stale(t))
        .filter(|record| query.scopes.is_empty() || query.scopes.contains(&record.scope))
        .filter(|record| query.tags.iter().all(|tag| record.tags.contains(tag)))
        .collect()
}

/// Applies the visibility rules at the query's effective instant, then
/// ranks. The stores call this; a ranker swap replaces the scoring and
/// inherits the rules unchanged, so it can change *which* visible records
/// answer a query but never *whether* a record is visible at all.
pub(crate) fn select(
    records: Vec<MemoryRecord>,
    query: &MemoryQuery,
    now: u64,
    ranker: &dyn Ranker,
) -> Vec<MemoryRecord> {
    select_ranked(records, query, now, ranker)
        .records
        .into_iter()
        .map(|ranked| ranked.record)
        .collect()
}

/// [`select`], keeping the scores and naming the ranker that answered.
pub(crate) fn select_ranked(
    records: Vec<MemoryRecord>,
    query: &MemoryQuery,
    now: u64,
    ranker: &dyn Ranker,
) -> Ranking {
    ranker.observe(&records);
    let candidates = visible(records, query, now);
    ranker.rank(candidates, query)
}

/// How a search was ranked, and why a configured ranker did not answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RankMode {
    /// The keyword ranker answered.
    Keyword,
    /// The vector index answered.
    Semantic,
    /// Vectors were configured but unavailable, so keywords answered.
    /// The reason is the one a tool reply prints.
    Fallback(&'static str),
}

impl RankMode {
    /// The mode as a reply names it.
    pub fn label(self) -> &'static str {
        match self {
            Self::Keyword => "keywords",
            Self::Semantic => "vectors",
            Self::Fallback(reason) => reason,
        }
    }

    /// Why vectors did not answer, when they were configured.
    pub fn reason(self) -> Option<&'static str> {
        match self {
            Self::Fallback(reason) => Some(reason),
            _ => None,
        }
    }
}

/// One record and the number that placed it.
#[derive(Clone, Debug)]
pub struct Ranked {
    /// The record, as the store holds it.
    pub record: MemoryRecord,
    /// A cosine under [`RankMode::Semantic`], the fraction of query terms
    /// matched under the keyword mode. The two scales compare within one
    /// reply, never across modes, and `None` when the query had no text.
    pub score: Option<f32>,
}

/// A search's answer: the records, and the ranker that produced them.
#[derive(Clone, Debug)]
pub struct Ranking {
    /// Ordered best-first, truncated to the query's limit.
    pub records: Vec<Ranked>,
    /// Which ranker answered.
    pub mode: RankMode,
}

/// The ranking policy: ordered best-first under whatever method, over a
/// candidate set that already passed every visibility rule.
pub trait Ranker: Send + Sync {
    /// Ranks `candidates` best-first, truncates to `query.limit`, and may
    /// use every field of `query` except the ones `visible` already
    /// applied. An empty `text` means recent, which is contract, not rank
    /// internals: ties break by `updated_at` descending, then id.
    fn rank(&self, candidates: Vec<MemoryRecord>, query: &MemoryQuery) -> Ranking;

    /// Sees the store's raw record set, dead and out-of-window included,
    /// before the visibility rules run, on every search. The default does
    /// nothing; a ranker that maintains an index refreshes its stale
    /// entries here instead of hooking every write.
    fn observe(&self, _records: &[MemoryRecord]) {}
}

/// A store holds its ranker boxed; a frontend that also keeps the
/// concrete ranker for its warm job or status card passes an `Arc`
/// instead of writing a second implementation. `Arc<T>` ranks like `T`.
impl<T: Ranker + ?Sized> Ranker for Arc<T> {
    fn rank(&self, candidates: Vec<MemoryRecord>, query: &MemoryQuery) -> Ranking {
        (**self).rank(candidates, query)
    }

    fn observe(&self, records: &[MemoryRecord]) {
        (**self).observe(records);
    }
}

/// The v1 ranker: keyword coverage weighted by rarity, then recency.
///
/// A record answers when it contains at least one query term; the rule is
/// no longer "every term must appear", which made a natural-language
/// query return nothing because one stopword was absent. Term frequency
/// is not signal (a body repeating "git" thirteen times is not about
/// git), so a term counts once, and a term's weight falls as more of the
/// visible set contains it. A tag hit weighs double a body mention: a
/// tag is a declaration, a body is a mention.
#[derive(Debug, Default, Clone, Copy)]
pub struct KeywordRanker;

impl Ranker for KeywordRanker {
    fn rank(&self, candidates: Vec<MemoryRecord>, query: &MemoryQuery) -> Ranking {
        keyword_rank(candidates, query)
    }
}

fn keyword_rank(candidates: Vec<MemoryRecord>, query: &MemoryQuery) -> Ranking {
    let terms: Vec<String> = query
        .text
        .to_lowercase()
        .split_whitespace()
        .filter(|term| !STOPWORDS.contains(term))
        .map(str::to_owned)
        .collect();
    if terms.is_empty() {
        let scored = candidates
            .into_iter()
            .map(|record| (0.0, record.status.is_dead(), record, None))
            .collect();
        return finish(scored, query.limit, RankMode::Keyword);
    }
    // Inverse document frequency over the candidate set: the rarity of a
    // term in the records this query may see, not in the corpus at large.
    let n = candidates.len() as f32;
    let weights: Vec<f32> = terms
        .iter()
        .map(|term| {
            let df = candidates
                .iter()
                .filter(|record| hit(record, term).is_some())
                .count() as f32;
            ((n + 1.0) / (df + 1.0)).ln() + 1.0
        })
        .collect();
    let scored = candidates
        .into_iter()
        .filter_map(|record| {
            let mut points = 0.0;
            let mut matched = 0;
            for (term, weight) in terms.iter().zip(&weights) {
                match hit(&record, term) {
                    Some(true) => {
                        points += 2.0 * weight;
                        matched += 1;
                    }
                    Some(false) => {
                        points += *weight;
                        matched += 1;
                    }
                    None => {}
                }
            }
            let dead = record.status.is_dead();
            let coverage = matched as f32 / terms.len() as f32;
            (points > 0.0).then_some((points, dead, record, Some(coverage)))
        })
        .collect();
    finish(scored, query.limit, RankMode::Keyword)
}

/// Where `term` appears in `record`: `Some(true)` for a tag, `Some(false)`
/// for a body mention, `None` when absent. Presence only, repeats count
/// once.
fn hit(record: &MemoryRecord, term: &str) -> Option<bool> {
    if record.tags.iter().any(|tag| tag.contains(term)) {
        return Some(true);
    }
    record.body.to_lowercase().contains(term).then_some(false)
}

/// The order every ranker must honor at the end: a dead record below
/// every live one, then the score, then recency, then id. Deterministic
/// and total, so two runs over one store never disagree.
fn finish(
    mut scored: Vec<(f32, bool, MemoryRecord, Option<f32>)>,
    limit: u32,
    mode: RankMode,
) -> Ranking {
    scored.sort_by(|a, b| {
        a.1.cmp(&b.1)
            .then_with(|| b.0.total_cmp(&a.0))
            .then_with(|| b.2.updated_at.cmp(&a.2.updated_at))
            .then_with(|| b.2.id.cmp(&a.2.id))
    });
    scored.truncate(limit as usize);
    Ranking {
        records: scored
            .into_iter()
            .map(|(_, _, record, score)| Ranked { record, score })
            .collect(),
        mode,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::record::{Decay, Source, Status};

    fn record(id: &str, updated_at: u64, body: &str, tags: &[&str]) -> MemoryRecord {
        MemoryRecord {
            id: id.to_owned(),
            scope: Scope::Global,
            tags: tags.iter().map(|tag| (*tag).to_owned()).collect(),
            body: body.to_owned(),
            created_at: 0,
            updated_at,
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

    fn ids(ranking: Ranking) -> Vec<String> {
        ranking
            .records
            .into_iter()
            .map(|ranked| ranked.record.id)
            .collect()
    }

    fn ids_of(records: Vec<MemoryRecord>) -> Vec<String> {
        records.into_iter().map(|record| record.id).collect()
    }

    #[test]
    fn an_empty_query_means_recent() {
        let records = vec![
            record("a", 1, "old", &[]),
            record("b", 9, "new", &[]),
            record("c", 5, "mid", &[]),
        ];
        assert_eq!(
            ids(keyword_rank(records, &MemoryQuery::new(""))),
            ["b", "c", "a"]
        );
    }

    #[test]
    fn equal_recency_breaks_ties_by_id() {
        let records = vec![record("a", 7, "x", &[]), record("b", 7, "y", &[])];
        assert_eq!(
            ids(keyword_rank(records, &MemoryQuery::new(""))),
            ["b", "a"]
        );
    }

    #[test]
    fn a_term_miss_excludes_the_record() {
        let records = vec![record("a", 1, "deploys", &[]), record("b", 2, "tests", &[])];
        assert_eq!(
            ids(keyword_rank(records, &MemoryQuery::new("deploy"))),
            ["a"]
        );
    }

    #[test]
    fn a_tag_hit_outranks_a_body_hit_even_when_older() {
        let records = vec![
            record("old-tagged", 1, "unrelated", &["deploy"]),
            record("new-body", 9, "deploy", &[]),
        ];
        assert_eq!(
            ids(keyword_rank(records, &MemoryQuery::new("deploy"))),
            ["old-tagged", "new-body"]
        );
    }

    #[test]
    fn matching_is_case_insensitive_and_multiplicative() {
        let records = vec![
            record("both", 1, "Deploy the DEPLOYS", &["deploy"]),
            record("body", 2, "deploy", &[]),
        ];
        assert_eq!(
            ids(keyword_rank(records, &MemoryQuery::new("DEPLOY"))),
            ["both", "body"]
        );
    }

    #[test]
    fn scope_and_tag_filters_apply_before_ranking() {
        let mut tagged = record("tagged", 1, "content", &["wanted"]);
        tagged.scope = Scope::Workspace("/w".into());
        let global = record("global", 9, "content", &[]);
        let query = MemoryQuery::new("content")
            .with_scopes([Scope::Global])
            .with_tags(["wanted"]);
        let found = select(vec![tagged, global], &query, 1, &KeywordRanker);
        assert!(found.is_empty());
    }

    #[test]
    fn the_limit_truncates_after_ranking() {
        let records = vec![
            record("a", 1, "wasm", &[]),
            record("b", 3, "wasm", &[]),
            record("c", 2, "wasm", &[]),
        ];
        let query = MemoryQuery::new("wasm").with_limit(2);
        assert_eq!(ids(keyword_rank(records, &query)), ["b", "c"]);
    }

    #[test]
    fn a_partial_match_answers_below_full_coverage() {
        let records = vec![
            record("one", 1, "rust and wasm", &[]),
            record("partial", 9, "rust only", &[]),
        ];
        // Both answer: the old rule demanded every term and returned
        // nothing for a query whose second word was absent.
        assert_eq!(
            ids(keyword_rank(records, &MemoryQuery::new("rust wasm"))),
            ["one", "partial"]
        );
    }

    #[test]
    fn a_query_with_no_matching_term_returns_nothing() {
        let records = vec![record("a", 1, "deploys", &[])];
        assert!(keyword_rank(records, &MemoryQuery::new("apartment")).records.is_empty());
    }

    #[test]
    fn a_sentence_is_scored_on_its_content_words() {
        let records = vec![
            record("house", 1, "already bought the house in Toulouse", &[]),
            record("account", 2, "the git account", &[]),
        ];
        let query = MemoryQuery::new("did valentin buy the apartment yet");
        // "did", "the", "yet" are dropped, "apartment" is absent
        // everywhere, and "buy" is not "bought": what answers is the
        // record sharing no verb with the question, which is the residual
        // only a semantic ranker can close.
        assert!(keyword_rank(records, &query).records.is_empty());

        let records = vec![
            record("house", 1, "already bought the house in Toulouse", &[]),
            record("account", 2, "the git account", &[]),
        ];
        let found = keyword_rank(records, &MemoryQuery::new("did valentin buy the house yet"));
        assert_eq!(ids(found), ["house"]);
    }

    #[test]
    fn a_rare_term_outweighs_a_common_one() {
        let mut records: Vec<MemoryRecord> = (0..9)
            .map(|n| record(&format!("common-{n}"), 9, "deploy the service", &[]))
            .collect();
        records.push(record("rare", 1, "deploy the apartment", &[]));
        // "deploy" is in every record and carries almost nothing; the
        // older record wins on "apartment" alone.
        let query = MemoryQuery::new("deploy apartment").with_limit(1);
        assert_eq!(ids(keyword_rank(records, &query)), ["rare"]);
    }

    #[test]
    fn a_dead_record_never_outranks_a_live_one() {
        let mut old = record("old", 5, "deploy", &[]);
        old.status = Status::Superseded {
            by: "new".to_owned(),
            at: 9,
        };
        let fresh = record("new", 1, "deploy", &[]);
        let found = keyword_rank(
            vec![old, fresh],
            &MemoryQuery::new("deploy").include_superseded(),
        );
        assert_eq!(ids(found), ["new", "old"]);
    }

    #[test]
    fn select_applies_the_default_visibility_rules() {
        let day = crate::record::DAY_MILLIS;
        let mut expired = record("expired", 1, "quote", &[]);
        expired.valid_until = Some(day);
        let mut dead = record("dead", 1, "veto", &[]);
        dead.status = Status::Retracted {
            why: "wrong".to_owned(),
            at: day,
        };
        let mut future = record("future", 1, "plan", &[]);
        future.valid_from = 2 * day;
        let live = record("live", 1, "stable", &[]);

        let found = select(
            vec![expired.clone(), dead.clone(), future.clone(), live.clone()],
            &MemoryQuery::new(""),
            day,
            &KeywordRanker,
        );
        assert_eq!(ids_of(found), ["live"]);

        let widened = select(
            vec![expired.clone(), dead.clone(), future.clone(), live.clone()],
            &MemoryQuery::new("").include_superseded(),
            day,
            &KeywordRanker,
        );
        assert_eq!(
            ids_of(widened),
            ["live", "dead"],
            "the window rule holds even widened; the dead one ranks below"
        );

        let replayed = select(
            vec![expired, dead, future, live],
            &MemoryQuery::new("").as_of(day - 1),
            day,
            &KeywordRanker,
        );
        // At day-1 all three existed, had started, and were still active
        // *at that instant*, the set is what as_of owes; the order among
        // them stays the ranker's business.
        assert_eq!(replayed.len(), 3);
        assert!(!ids_of(replayed).contains(&"future".to_owned()));
    }
}
