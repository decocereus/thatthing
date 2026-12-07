pub mod classifier;
pub mod embed;
pub mod enrich;
mod hybrid;
pub mod pipeline;
pub mod sqlite;

pub use classifier::{
    build_classifier, Classification, Classifier, ClassifyInput, JevClassifier, LocalClassifier,
};
pub use enrich::{enrich_url, enrich_url_with, preview_url, EnrichOptions, EnrichedContent};
pub use pipeline::{
    apply_enrichment_to_item, apply_enrichment_to_request, capture_with_enrichment,
    capture_without_enrichment, delete_capture_locked, enrich_capture_by_id, enrichment_target,
    find_duplicate, initial_capture_type, update_capture, update_loaded_capture, CaptureOutcome,
    ENRICHMENT_DONE, ENRICHMENT_FAILED, ENRICHMENT_PENDING,
};
pub use embed::{
    build_embedder, embedding_text_and_hash, Embedder, OpenAiCompatEmbedder, SemanticEngine, APPLE_MODEL_ID,
};
#[cfg(target_os = "macos")]
pub use embed::AppleContextualEmbedder;
pub use sqlite::{BrainIndex, CaptureFilter, PendingEmbedding, SemanticQuery};
