pub mod brain;
pub mod classifier;
pub mod embed;
pub mod enrich;
mod hybrid;
pub mod pipeline;
pub mod sqlite;

pub use brain::{
    build_brain_graph, capture_maturity, growth_stage, BrainCaptureRow, BrainGraphOptions, BrainLinkRow, BrainRoot,
    BrainSnapshot, MAX_BRAIN_POINTS,
};
pub use classifier::{
    build_classifier, Classification, Classifier, ClassifyInput, JevClassifier, LocalClassifier,
};
pub use enrich::{enrich_url, enrich_url_with, preview_url, EnrichOptions, EnrichedContent};
pub use pipeline::{
    apply_auto_links, apply_enrichment_to_item, apply_enrichment_to_request, capture_with_enrichment,
    capture_without_enrichment, delete_capture_locked, enrich_capture_by_id, enrichment_target,
    find_duplicate, initial_capture_type, link_capture, resolve_link_target, unlink_capture,
    update_capture, update_loaded_capture, CaptureOutcome, ENRICHMENT_DONE, ENRICHMENT_FAILED,
    ENRICHMENT_PENDING, MAX_AUTO_LINKS,
};
pub use embed::{
    build_embedder, embedding_text_and_hash, Embedder, EmbeddingFields, OpenAiCompatEmbedder, SemanticEngine, APPLE_MODEL_ID,
};
#[cfg(target_os = "macos")]
pub use embed::AppleContextualEmbedder;
pub use sqlite::{BrainIndex, CaptureFilter, PendingEmbedding, SemanticQuery};
