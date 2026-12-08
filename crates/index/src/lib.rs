pub mod brain;
pub mod classifier;
pub mod decisions;
pub mod embed;
pub mod enrich;
pub mod grouping;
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
pub use decisions::{
    build_decision_engine, build_decision_engine_with_env, split_group_choice, validate_endpoint,
    CustomDecisionsEngine, DecisionCandidateNeighbor, DecisionEngine, DecisionImage, DecisionInput,
    DecisionOutcome, DecisionThresholds, DecisionsWire, FallbackDecisionEngine, GeminiDecisionsEngine,
    JevDecisionsEngine, LocalDecisionsEngine, IMAGE_CATEGORIES,
};
pub use grouping::{
    build_group_naming_prompt, clamp_min_cluster_size, cluster_ungrouped, default_similarity_floor,
    group_name_collides, match_existing_group, sanitize_generated_group_name, suggest_local_group_name,
    UngroupedVector,
};
pub use enrich::{
    enrich_url, enrich_url_with, fetch_youtube_captions_on_demand, format_transcript,
    is_youtube_url, preview_url, youtube_video_id, CaptionSegment, EnrichOptions, EnrichedContent,
    YouTubeCaptionOutcome, YouTubeCaptions,
};
pub use pipeline::{
    analyze_capture_by_id, apply_auto_links, apply_enrichment_to_item, apply_enrichment_to_request, capture_with_enrichment,
    capture_without_enrichment, classification_content, delete_capture_locked, enrich_capture_by_id, enrichment_target,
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
