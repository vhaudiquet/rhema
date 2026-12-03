//! The provider: one OpenAI-shaped route over reqwest, feature
//! `native`.

use std::time::Duration;

use async_trait::async_trait;
use reqwest::Client;

use rhema_embedding::{EmbedError, EmbedRole, EmbeddingProvider, ModelId};

use crate::wire::{Item, Request, Response};

/// The route every gateway serves: `{base}/embeddings`.
pub const PATH: &str = "/embeddings";

/// How long one call may take. A query embedding is usually under
/// 150 ms; a cold local model is slower, and this is the ceiling the
/// adapter enforces, independent of the ranker's own budget.
pub const TIMEOUT: Duration = Duration::from_secs(3);

/// The user agent the adapter sends, the house spelling.
pub const USER_AGENT: &str = concat!("rhema/", env!("CARGO_PKG_VERSION"));

/// One gateway that speaks the OpenAI embeddings shape: OpenAI itself,
/// the opencode inference gateway, Mistral, llama.cpp with
/// `--embeddings`, TEI, vLLM, LM Studio.
///
/// The `base_url` is the versioned root the vendor documents, for
/// example `https://api.openai.com/v1`; the adapter appends
/// [`PATH`]. An empty key is allowed for a local server that does not
/// check one.
pub struct OpenAiEmbeddings {
    base_url: String,
    api_key: String,
    model: String,
    provider: String,
    dim: usize,
    dimensions: Option<usize>,
    query_prefix: String,
    document_prefix: String,
    timeout: Duration,
    http: Client,
}

impl OpenAiEmbeddings {
    /// A provider against `base_url` with no prefixes and a three
    /// second timeout. `dim` is the length the model returns: the
    /// settings test route discovers it, nobody types it.
    pub fn new(
        base_url: impl Into<String>,
        api_key: impl Into<String>,
        model: impl Into<String>,
        dim: usize,
    ) -> Self {
        Self {
            base_url: base_url.into().trim_end_matches('/').to_owned(),
            api_key: api_key.into(),
            model: model.into(),
            provider: "openai".to_owned(),
            dim,
            dimensions: None,
            query_prefix: String::new(),
            document_prefix: String::new(),
            timeout: TIMEOUT,
            http: Client::builder()
                .connect_timeout(Duration::from_secs(10))
                .user_agent(USER_AGENT)
                .build()
                .expect("a client builder with only timeouts cannot fail"),
        }
    }

    /// Names the provider in the model id: `opencode`, `mistral`,
    /// `llama-cpp`. The index file is keyed by it, so two gateways
    /// serving the same model name never share one.
    pub fn with_provider(mut self, provider: impl Into<String>) -> Self {
        self.provider = provider.into();
        self
    }

    /// Asks for a shorter vector, when the model accepts it. `dim`
    /// must name the same length, or every response fails the batch
    /// check with a dimension error.
    pub fn with_dimensions(mut self, dimensions: usize) -> Self {
        self.dimensions = Some(dimensions);
        self
    }

    /// The instructions a retrieval model expects on each side, for
    /// local e5 or nomic builds. OpenAI and the gateways want none.
    pub fn with_prefixes(mut self, query: impl Into<String>, document: impl Into<String>) -> Self {
        self.query_prefix = query.into();
        self.document_prefix = document.into();
        self
    }

    /// The per-call ceiling.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    fn revision(&self) -> String {
        // The fields that change the output without changing the model
        // name. FNV-1a: stable across runs and platforms, which is what
        // an index filename needs.
        let mut hash = 0xcbf2_9ce4_8422_2325u64;
        for byte in self
            .model
            .bytes()
            .chain(self.dim.to_le_bytes())
            .chain(self.query_prefix.bytes())
            .chain(self.document_prefix.bytes())
            .chain(self.dimensions.unwrap_or(0).to_le_bytes())
        {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        format!("{hash:016x}")
    }

    fn text(&self, role: EmbedRole, text: &str) -> String {
        let prefix = match role {
            EmbedRole::Query => &self.query_prefix,
            EmbedRole::Document => &self.document_prefix,
        };
        format!("{prefix}{text}")
    }
}

#[async_trait]
impl EmbeddingProvider for OpenAiEmbeddings {
    fn id(&self) -> ModelId {
        ModelId {
            provider: self.provider.clone(),
            model: self.model.clone(),
            dim: self.dim,
            revision: self.revision(),
        }
    }

    async fn embed(&self, role: EmbedRole, batch: &[String]) -> Result<Vec<Vec<f32>>, EmbedError> {
        let vectors = self.probe(role, batch).await?;
        EmbedError::check_batch(&self.id(), batch.len(), &vectors)?;
        Ok(vectors)
    }
}

impl OpenAiEmbeddings {
    /// One batch, without the declared-dim check: what the settings test
    /// route calls to discover `dim` before an index exists. `embed` is
    /// this plus [`EmbedError::check_batch`]. Everything else, including
    /// the role prefixes and the timeout, behaves the same.
    pub async fn probe(
        &self,
        role: EmbedRole,
        batch: &[String],
    ) -> Result<Vec<Vec<f32>>, EmbedError> {
        if batch.is_empty() {
            return Ok(Vec::new());
        }
        let input: Vec<String> = batch.iter().map(|text| self.text(role, text)).collect();
        let request = Request {
            model: &self.model,
            input: &input,
            dimensions: self.dimensions,
        };
        let mut call = self
            .http
            .post(format!("{}{PATH}", self.base_url))
            .header(reqwest::header::ACCEPT, "application/json")
            .timeout(self.timeout)
            .json(&request);
        if !self.api_key.is_empty() {
            call = call.bearer_auth(&self.api_key);
        }
        let response = call.send().await.map_err(|error| {
            if error.is_timeout() {
                EmbedError::Timeout
            } else {
                EmbedError::Transport(error.to_string())
            }
        })?;
        let status = response.status().as_u16();
        if !response.status().is_success() {
            let head = response.text().await.unwrap_or_default();
            return Err(EmbedError::from_status(status, &head));
        }
        let body: Response = response
            .json()
            .await
            .map_err(|error| EmbedError::Parse(error.to_string()))?;
        let mut items: Vec<Item> = body.data;
        items.sort_by_key(|item| item.index);
        Ok(items.into_iter().map(|item| item.embedding).collect())
    }
}
