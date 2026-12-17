use crate::sqlite::{PendingEmbedding, SemanticQuery};
use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use std::collections::{HashSet, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use thatthing_protocol::{CaptureItem, EmbeddingConfig};

pub const APPLE_MODEL_ID: &str = "apple-nl-contextual-en-v1";
/// Library-relative similarity an automatic link needs when a model sets no value of its own.
pub const DEFAULT_LINK_THRESHOLD: f32 = 0.30;

/// Text sent to an embedder is cut to this many characters (well inside BERT's 512 tokens).
const EMBED_INPUT_MAX_CHARS: usize = 2_000;
const BODY_PREFIX_CHARS: usize = 1_800;
const QUERY_CACHE_CAPACITY: usize = 64;
const BACKFILL_BATCH: usize = 16;
const BACKFILL_MAX_FAILURES: usize = 3;
const HTTP_TIMEOUT: Duration = Duration::from_secs(15);

#[async_trait]
pub trait Embedder: Send + Sync {
    /// Stable id stored next to every vector; vectors from different ids are never compared.
    fn model_id(&self) -> &str;
    /// Vector length. HTTP providers report 0 until their first successful call.
    fn dim(&self) -> usize;
    /// Minimum cosine similarity a capture with no lexical match needs before it is shown.
    fn semantic_floor(&self) -> f32;
    /// In pools of 3+ embedded captures, a pure-semantic hit must also be within this much of
    /// the best similarity, so a vague query does not return every mediocre capture.
    fn semantic_margin(&self) -> f32;
    /// Minimum library-relative similarity (see [`crate::similarity::CenteredLibrary`]) for an
    /// automatic link between two captures. `decisions.link_threshold` overrides it.
    fn link_threshold(&self) -> f32 {
        DEFAULT_LINK_THRESHOLD
    }
    /// L2-normalized embedding of `text`. Fails on empty input.
    async fn embed(&self, text: &str) -> Result<Vec<f32>>;
}

/// Blocking: loading Apple's model takes about a second. Call it from a blocking thread.
pub fn build_embedder(cfg: &EmbeddingConfig) -> Option<Arc<dyn Embedder>> {
    match cfg.provider.trim().to_ascii_lowercase().as_str() {
        "none" | "off" | "disabled" => None,
        "" | "auto" => load_apple(),
        "apple" => {
            let e = load_apple();
            if e.is_none() {
                tracing::warn!(
                    "embeddings.provider = \"apple\" but NLContextualEmbedding is unavailable (needs macOS 14+ with English assets); semantic search is off"
                );
            }
            e
        }
        "openai" | "ollama" | "http" => match OpenAiCompatEmbedder::new(cfg) {
            Ok(e) => Some(Arc::new(e)),
            Err(e) => {
                tracing::warn!("embedding endpoint misconfigured, semantic search is off: {e:#}");
                None
            }
        },
        other => {
            tracing::warn!("unknown embeddings.provider {other:?}; semantic search is off");
            None
        }
    }
}

#[cfg(target_os = "macos")]
fn load_apple() -> Option<Arc<dyn Embedder>> {
    AppleContextualEmbedder::load().map(|e| Arc::new(e) as Arc<dyn Embedder>)
}

#[cfg(not(target_os = "macos"))]
fn load_apple() -> Option<Arc<dyn Embedder>> {
    None
}

fn truncate_chars(s: &str, max: usize) -> &str {
    match s.char_indices().nth(max) {
        Some((i, _)) => &s[..i],
        None => s,
    }
}

fn collapse_ws(s: &str) -> String {
    thatthing_core::collapse_whitespace(s)
}

pub fn l2_normalize(v: &mut [f32]) -> bool {
    let norm = v
        .iter()
        .map(|x| f64::from(*x) * f64::from(*x))
        .sum::<f64>()
        .sqrt();
    if !norm.is_finite() || norm < 1e-12 {
        return false;
    }
    for x in v.iter_mut() {
        *x = (f64::from(*x) / norm) as f32;
    }
    true
}

#[derive(Debug, Clone, Copy, Default)]
pub struct EmbeddingFields<'a> {
    pub title: &'a str,
    pub intent: &'a str,
    pub tags: &'a [String],
    pub space: &'a str,
    pub group: Option<&'a str>,
    pub media_category: Option<&'a str>,
    pub summary: Option<&'a str>,
    pub body: &'a str,
}

pub fn embedding_text(f: EmbeddingFields<'_>) -> String {
    let body = collapse_ws(f.body);
    [
        collapse_ws(f.title),
        collapse_ws(f.intent),
        f.tags.join(", "),
        f.space.replace('-', " "),
        f.group
            .map(|g| g.replace(['/', '-'], " "))
            .unwrap_or_default(),
        f.media_category
            .map(|m| m.replace('-', " "))
            .unwrap_or_default(),
        f.summary.map(collapse_ws).unwrap_or_default(),
        truncate_chars(&body, BODY_PREFIX_CHARS).to_string(),
    ]
    .into_iter()
    .filter(|p| !p.trim().is_empty())
    .collect::<Vec<_>>()
    .join("\n")
}

pub fn embedding_hash(text: &str) -> String {
    blake3::hash(text.as_bytes()).to_hex().to_string()
}

pub fn embedding_text_and_hash(item: &CaptureItem) -> (String, String) {
    let fm = &item.frontmatter;
    let text = embedding_text(EmbeddingFields {
        title: &fm.title,
        intent: &fm.intent,
        tags: &fm.tags,
        space: &fm.space,
        group: fm.group.as_deref(),
        media_category: fm.media_category.as_deref(),
        summary: fm.summary.as_deref(),
        body: &item.body,
    });
    let hash = embedding_hash(&text);
    (text, hash)
}

#[derive(Debug)]
struct UnembeddableInput(&'static str);

impl std::fmt::Display for UnembeddableInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for UnembeddableInput {}

#[cfg(target_os = "macos")]
mod apple {
    use super::*;
    use std::ffi::{c_char, c_int, c_void};

    unsafe extern "C" {
        fn thatthing_nl_embedder_create(out_dim: *mut usize) -> *mut c_void;
        fn thatthing_nl_embedder_embed(
            handle: *mut c_void,
            utf8: *const c_char,
            len: usize,
            out_buf: *mut f32,
            buf_len: usize,
        ) -> c_int;
        fn thatthing_nl_embedder_destroy(handle: *mut c_void);
    }

    struct Handle(*mut c_void);

    // SAFETY: the Objective-C object is retained by this handle and every use goes through the
    // owning `Mutex`, so it is never accessed from two threads at once.
    unsafe impl Send for Handle {}

    impl Drop for Handle {
        fn drop(&mut self) {
            // SAFETY: the pointer came from `thatthing_nl_embedder_create` and is released once.
            unsafe { thatthing_nl_embedder_destroy(self.0) }
        }
    }

    pub struct AppleContextualEmbedder {
        handle: Arc<Mutex<Handle>>,
        dim: usize,
    }

    impl AppleContextualEmbedder {
        /// Load the model, or `None` before macOS 14 or when its assets are not installed.
        /// Blocking (about a second on first load).
        pub fn load() -> Option<Self> {
            let mut dim = 0usize;
            // SAFETY: `dim` is a valid out-pointer for the duration of the call.
            let ptr = unsafe { thatthing_nl_embedder_create(&mut dim) };
            if ptr.is_null() {
                return None;
            }
            let handle = Handle(ptr);
            if dim == 0 {
                return None;
            }
            Some(Self {
                handle: Arc::new(Mutex::new(handle)),
                dim,
            })
        }
    }

    fn embed_with(handle: &Mutex<Handle>, dim: usize, text: &str) -> Result<Vec<f32>> {
        let text = truncate_chars(text.trim(), EMBED_INPUT_MAX_CHARS);
        if text.is_empty() {
            return Err(anyhow::Error::new(UnembeddableInput("nothing to embed")));
        }
        let mut out = vec![0f32; dim];
        let ok = {
            let guard = handle
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            // SAFETY: `text` is valid UTF-8 of `text.len()` bytes and `out` holds `dim` floats.
            unsafe {
                thatthing_nl_embedder_embed(
                    guard.0,
                    text.as_ptr().cast(),
                    text.len(),
                    out.as_mut_ptr(),
                    dim,
                )
            }
        };
        if ok != 1 {
            return Err(anyhow::Error::new(UnembeddableInput(
                "NLContextualEmbedding returned no vector",
            )));
        }
        Ok(out)
    }

    #[async_trait]
    impl Embedder for AppleContextualEmbedder {
        fn model_id(&self) -> &str {
            APPLE_MODEL_ID
        }
        fn dim(&self) -> usize {
            self.dim
        }
        /// Mean-pooled BERT vectors are anisotropic: unrelated text still scores 0.6–0.7, while
        /// real conceptual matches measured 0.87–0.92 on macOS 26.
        fn semantic_floor(&self) -> f32 {
            0.83
        }
        fn semantic_margin(&self) -> f32 {
            0.045
        }
        /// Measured on the 125-capture retrieval corpus after centering: pairs in the same group
        /// have a median of 0.43, pairs from different spaces a 90th percentile of 0.22.
        fn link_threshold(&self) -> f32 {
            0.30
        }
        async fn embed(&self, text: &str) -> Result<Vec<f32>> {
            let handle = self.handle.clone();
            let dim = self.dim;
            let text = text.to_string();
            tokio::task::spawn_blocking(move || embed_with(&handle, dim, &text))
                .await
                .context("embedding task failed")?
        }
    }
}

#[cfg(target_os = "macos")]
pub use apple::AppleContextualEmbedder;

/// Any OpenAI-compatible embeddings endpoint (`POST {model, input}` → `data[0].embedding`).
/// Also accepts Ollama's native `{embedding: [...]}` response shape.
pub struct OpenAiCompatEmbedder {
    client: reqwest::Client,
    endpoint: String,
    model: String,
    api_key_env: String,
    dim: AtomicUsize,
}

impl OpenAiCompatEmbedder {
    pub fn new(cfg: &EmbeddingConfig) -> Result<Self> {
        let endpoint = thatthing_core::validate_http_url(&cfg.endpoint)
            .with_context(|| format!("invalid embeddings.endpoint {:?}", cfg.endpoint))?;
        if cfg.model.trim().is_empty() {
            bail!("embeddings.model is empty");
        }
        let client = reqwest::Client::builder()
            .timeout(HTTP_TIMEOUT)
            .connect_timeout(Duration::from_secs(2))
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        Ok(Self {
            client,
            endpoint,
            model: cfg.model.trim().to_string(),
            api_key_env: cfg.api_key_env.trim().to_string(),
            dim: AtomicUsize::new(0),
        })
    }
}

#[async_trait]
impl Embedder for OpenAiCompatEmbedder {
    fn model_id(&self) -> &str {
        &self.model
    }
    fn dim(&self) -> usize {
        self.dim.load(Ordering::Relaxed)
    }
    fn semantic_floor(&self) -> f32 {
        0.35
    }
    fn semantic_margin(&self) -> f32 {
        0.12
    }
    /// Centering removes most of the difference between embedding models, so this starts from
    /// the value measured for Apple's model.
    fn link_threshold(&self) -> f32 {
        0.30
    }
    async fn embed(&self, text: &str) -> Result<Vec<f32>> {
        let text = truncate_chars(text.trim(), EMBED_INPUT_MAX_CHARS);
        if text.is_empty() {
            return Err(anyhow::Error::new(UnembeddableInput("nothing to embed")));
        }
        let mut req = self
            .client
            .post(&self.endpoint)
            .json(&serde_json::json!({ "model": self.model, "input": text }));
        if !self.api_key_env.is_empty()
            && let Some(key) = std::env::var(&self.api_key_env)
                .ok()
                .filter(|k| !k.trim().is_empty())
        {
            req = req.bearer_auth(key.trim());
        }
        let body: serde_json::Value = req
            .send()
            .await
            .context("embedding request failed")?
            .error_for_status()
            .context("embedding endpoint returned an error")?
            .json()
            .await
            .context("embedding response is not JSON")?;
        let values = body
            .pointer("/data/0/embedding")
            .or_else(|| body.get("embedding"))
            .and_then(|v| v.as_array())
            .context("embedding response has no `data[0].embedding`")?;
        let mut vector: Vec<f32> = values
            .iter()
            .map(|v| v.as_f64().map(|f| f as f32))
            .collect::<Option<_>>()
            .context("embedding contains non-numeric values")?;
        if vector.is_empty() || !l2_normalize(&mut vector) {
            bail!("embedding endpoint returned an empty or zero vector");
        }
        match self
            .dim
            .compare_exchange(0, vector.len(), Ordering::Relaxed, Ordering::Relaxed)
        {
            Ok(_) => {}
            Err(known) if known == vector.len() => {}
            Err(known) => bail!("embedding size changed from {known} to {}", vector.len()),
        }
        Ok(vector)
    }
}

struct QueryCache {
    entries: Mutex<VecDeque<(String, Arc<[f32]>)>>,
}

impl QueryCache {
    fn new() -> Self {
        Self {
            entries: Mutex::new(VecDeque::with_capacity(QUERY_CACHE_CAPACITY)),
        }
    }

    fn get(&self, key: &str) -> Option<Arc<[f32]>> {
        let mut entries = self.entries.lock().unwrap_or_else(|p| p.into_inner());
        let pos = entries.iter().position(|(k, _)| k == key)?;
        let entry = entries.remove(pos)?;
        let vector = entry.1.clone();
        entries.push_front(entry);
        Some(vector)
    }

    fn put(&self, key: String, vector: Arc<[f32]>) {
        let mut entries = self.entries.lock().unwrap_or_else(|p| p.into_inner());
        entries.retain(|(k, _)| *k != key);
        entries.push_front((key, vector));
        entries.truncate(QUERY_CACHE_CAPACITY);
    }
}

pub struct SemanticEngine {
    embedder: Arc<dyn Embedder>,
    queries: QueryCache,
    index_slots: tokio::sync::Semaphore,
}

impl SemanticEngine {
    pub fn new(embedder: Arc<dyn Embedder>) -> Self {
        Self {
            embedder,
            queries: QueryCache::new(),
            index_slots: tokio::sync::Semaphore::new(2),
        }
    }

    pub fn from_config(cfg: &EmbeddingConfig) -> Option<Arc<Self>> {
        let engine = build_embedder(cfg).map(|e| Arc::new(Self::new(e)));
        if let Some(e) = &engine {
            tracing::info!("semantic search enabled with {}", e.model_id());
        }
        engine
    }

    pub fn embedder(&self) -> &dyn Embedder {
        self.embedder.as_ref()
    }

    pub fn model_id(&self) -> &str {
        self.embedder.model_id()
    }

    pub fn semantic_query<'a>(&'a self, vector: &'a [f32]) -> SemanticQuery<'a> {
        SemanticQuery {
            model: self.embedder.model_id(),
            vector,
            floor: self.embedder.semantic_floor(),
            margin: self.embedder.semantic_margin(),
        }
    }

    /// Raw-cosine floor for grouping, which still compares uncentered vectors.
    pub fn auto_link_floor(&self) -> f32 {
        let floor = self.embedder.semantic_floor();
        floor + (1.0 - floor) * 0.25
    }

    /// Minimum library-relative similarity for an automatic link: the user's
    /// `decisions.link_threshold` when set, else the model's own default.
    pub fn link_threshold(&self, user_override: Option<f32>) -> f32 {
        user_override
            .filter(|t| t.is_finite())
            .map(|t| t.clamp(0.0, 1.0))
            .unwrap_or_else(|| self.embedder.link_threshold())
    }

    /// Minimum library-relative similarity for `brain_related` to show an unlinked capture.
    pub fn related_floor(&self) -> f32 {
        self.embedder.link_threshold() * 0.5
    }

    /// Minimum library-relative similarity for two facts to be reported as covering the same thing.
    pub fn overlap_threshold(&self) -> f32 {
        (self.embedder.link_threshold() + 0.25).min(0.95)
    }

    pub async fn query_vector(&self, query: &str) -> Result<Arc<[f32]>> {
        let collapsed = collapse_ws(query);
        let key = truncate_chars(&collapsed, EMBED_INPUT_MAX_CHARS).to_string();
        if key.is_empty() {
            bail!("empty query");
        }
        if let Some(hit) = self.queries.get(&key) {
            return Ok(hit);
        }
        let vector: Arc<[f32]> = self.embedder.embed(&key).await?.into();
        self.queries.put(key, vector.clone());
        Ok(vector)
    }

    pub async fn query_vector_within(&self, query: &str, timeout: Duration) -> Option<Arc<[f32]>> {
        match tokio::time::timeout(timeout, self.query_vector(query)).await {
            Ok(Ok(v)) => Some(v),
            Ok(Err(e)) => {
                tracing::debug!("query embedding failed, using lexical search only: {e:#}");
                None
            }
            Err(_) => {
                tracing::debug!(
                    "query embedding timed out after {timeout:?}, using lexical search only"
                );
                None
            }
        }
    }

    pub async fn embed_capture(&self, index_db: &Path, id: &str) -> Result<bool> {
        let pool = crate::pool::BrainPool::open(index_db)?;
        self.embed_capture_pool(&pool, id).await
    }

    pub async fn embed_capture_pool(
        &self,
        pool: &crate::pool::BrainPool,
        id: &str,
    ) -> Result<bool> {
        let _slot = self.index_slots.acquire().await?;
        let job = pool
            .with_read(|idx| idx.embedding_job_for_dim(id, self.model_id(), self.embedder.dim()))?;
        let Some(job) = job else {
            return Ok(false);
        };
        let vector = self.embedder.embed(&job.text).await?;
        pool.with_write(|idx| {
            idx.upsert_embedding(&job.capture_id, self.model_id(), &job.content_hash, &vector)
        })
    }

    pub async fn backfill(&self, index_db: &Path) -> Result<usize> {
        let pool = crate::pool::BrainPool::open(index_db)?;
        self.backfill_pool(&pool).await
    }

    pub async fn backfill_pool(&self, pool: &crate::pool::BrainPool) -> Result<usize> {
        let mut written = 0usize;
        let mut skip: HashSet<String> = HashSet::new();
        let mut failures = 0usize;
        loop {
            let jobs: Vec<PendingEmbedding> = pool
                .with_read(|idx| {
                    idx.embedding_jobs_for_dim(
                        self.model_id(),
                        self.embedder.dim(),
                        BACKFILL_BATCH + skip.len(),
                    )
                })?
                .into_iter()
                .filter(|j| !skip.contains(&j.capture_id))
                .take(BACKFILL_BATCH)
                .collect();
            if jobs.is_empty() {
                return Ok(written);
            }
            let mut done = Vec::with_capacity(jobs.len());
            for job in jobs {
                if job.text.trim().is_empty() {
                    skip.insert(job.capture_id);
                    continue;
                }
                let result = {
                    let _slot = self.index_slots.acquire().await?;
                    self.embedder.embed(&job.text).await
                };
                match result {
                    Ok(vector) => {
                        failures = 0;
                        done.push((job, vector));
                    }
                    Err(e) if e.downcast_ref::<UnembeddableInput>().is_some() => {
                        skip.insert(job.capture_id.clone());
                        tracing::debug!("skipping unembeddable capture {}: {e:#}", job.capture_id);
                    }
                    Err(e) => {
                        skip.insert(job.capture_id.clone());
                        failures += 1;
                        tracing::debug!("could not embed {}: {e:#}", job.capture_id);
                        if failures >= BACKFILL_MAX_FAILURES {
                            return Err(e.context(format!(
                                "embedding backfill stopped after {written} vector(s)"
                            )));
                        }
                    }
                }
            }
            if !done.is_empty() {
                let model = self.model_id();
                let dim = self.embedder.dim();
                pool.with_write(|idx| {
                    let rows: Vec<(&str, &str, &str, &[f32])> = done
                        .iter()
                        .map(|(j, v)| {
                            (
                                j.capture_id.as_str(),
                                model,
                                j.content_hash.as_str(),
                                v.as_slice(),
                            )
                        })
                        .collect();
                    let batch_written = idx.upsert_embeddings_batch(&rows)?;
                    written += batch_written;
                    if batch_written < done.len() {
                        for (j, _) in &done {
                            if idx
                                .embedding_job_for_dim(&j.capture_id, model, dim)?
                                .is_some()
                            {
                                skip.insert(j.capture_id.clone());
                            }
                        }
                    }
                    Ok(())
                })?;
            }
            tokio::task::yield_now().await;
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) struct ConceptEmbedder {
        pub calls: AtomicUsize,
    }

    pub(crate) const CONCEPTS: &[&[&str]] = &[
        &["retention", "pacing", "viewers", "hook", "cuts"],
        &["homepage", "landing", "midnight", "copy"],
        &["mutex", "deadlock", "concurrency", "lock"],
        &["sourdough", "bread", "fermentation", "baking"],
        &["pricing", "plans", "tiers", "billing"],
    ];

    pub(crate) fn concept_vector(text: &str) -> Vec<f32> {
        let lower = text.to_lowercase();
        let mut v = vec![0.0f32; CONCEPTS.len() + 1];
        v[CONCEPTS.len()] = 0.2;
        for (axis, words) in CONCEPTS.iter().enumerate() {
            for w in *words {
                if lower.contains(w) {
                    v[axis] += 1.0;
                }
            }
        }
        l2_normalize(&mut v);
        v
    }

    #[async_trait]
    impl Embedder for ConceptEmbedder {
        fn model_id(&self) -> &str {
            "test-concepts"
        }
        fn dim(&self) -> usize {
            CONCEPTS.len() + 1
        }
        fn semantic_floor(&self) -> f32 {
            0.35
        }
        fn semantic_margin(&self) -> f32 {
            0.12
        }
        async fn embed(&self, text: &str) -> Result<Vec<f32>> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if text.trim().is_empty() {
                bail!("nothing to embed");
            }
            Ok(concept_vector(text))
        }
    }

    #[test]
    fn canonical_text_is_stable_and_capped() {
        let tags = vec!["hooks".to_string(), "pacing".to_string()];
        let body = "é".repeat(5_000);
        let fields = |intent| EmbeddingFields {
            title: "Title",
            intent,
            tags: &tags,
            space: "video-editing",
            summary: Some("sum"),
            body: &body,
            ..Default::default()
        };
        let a = embedding_text(fields("why  it\nmatters"));
        let b = embedding_text(fields("why it matters"));
        assert_eq!(a, b);
        assert!(a.starts_with("Title\nwhy it matters\nhooks, pacing\nvideo editing\nsum\n"));
        assert_eq!(a.lines().last().unwrap().chars().count(), BODY_PREFIX_CHARS);
        assert_eq!(embedding_hash(&a), embedding_hash(&b));
        assert_ne!(embedding_hash(&a), embedding_hash("Title"));
        assert_eq!(embedding_hash(&a).len(), 64);
        assert_eq!(truncate_chars("héllo", 2), "hé");

        let grouped = embedding_text(EmbeddingFields {
            group: Some("storytelling/cold-open"),
            media_category: Some("ui-design"),
            ..fields("why it matters")
        });
        assert!(grouped.starts_with("Title\nwhy it matters\nhooks, pacing\nvideo editing\nstorytelling cold open\nui design\nsum\n"));
    }

    #[test]
    fn normalize_rejects_zero_vectors() {
        let mut v = vec![3.0, 4.0];
        assert!(l2_normalize(&mut v));
        assert!((v[0] - 0.6).abs() < 1e-6 && (v[1] - 0.8).abs() < 1e-6);
        assert!(!l2_normalize(&mut [0.0, 0.0]));
        assert!(!l2_normalize(&mut [f32::NAN, 1.0]));
    }

    #[tokio::test]
    async fn query_cache_reuses_vectors() {
        let embedder = Arc::new(ConceptEmbedder {
            calls: AtomicUsize::new(0),
        });
        let engine = SemanticEngine::new(embedder.clone());
        let a = engine.query_vector("pricing  tiers").await.unwrap();
        let b = engine.query_vector(" pricing tiers ").await.unwrap();
        assert!(Arc::ptr_eq(&a, &b));
        assert_eq!(embedder.calls.load(Ordering::SeqCst), 1);
        for i in 0..QUERY_CACHE_CAPACITY + 5 {
            engine.query_vector(&format!("q{i}")).await.unwrap();
        }
        assert_eq!(
            engine.queries.entries.lock().unwrap().len(),
            QUERY_CACHE_CAPACITY
        );
        assert!(engine.query_vector("   ").await.is_err());
    }

    #[test]
    fn provider_none_and_unknown_disable_embeddings() {
        for provider in ["none", "bogus"] {
            let cfg = EmbeddingConfig {
                provider: provider.into(),
                ..Default::default()
            };
            assert!(build_embedder(&cfg).is_none());
        }
        let cfg = EmbeddingConfig {
            provider: "openai".into(),
            endpoint: "not a url".into(),
            ..Default::default()
        };
        assert!(build_embedder(&cfg).is_none());
        let cfg = EmbeddingConfig {
            provider: "openai".into(),
            ..Default::default()
        };
        let e = build_embedder(&cfg).unwrap();
        assert_eq!(e.model_id(), "nomic-embed-text");
        assert_eq!(e.dim(), 0);
    }
}
