mod batch;
pub mod brain;
pub mod classifier;
pub mod decisions;
pub mod embed;
pub mod enrich;
pub mod grouping;
mod hybrid;
mod passage;
pub mod pipeline;
pub mod pool;
mod relink;
mod review;
pub mod similarity;
pub mod sqlite;
pub mod titles;
pub mod vault_store;

pub use batch::{
    BatchOutcome, LinkEnd, MAX_BATCH_ITEMS, MAX_BATCH_LINKS, SaveItem, SaveLink, SaveStatus,
    SavedItem, SavedLink, Saver,
};
pub use brain::{
    BrainCaptureRow, BrainGraphOptions, BrainLinkRow, BrainRoot, BrainSnapshot, MAX_BRAIN_POINTS,
    build_brain_graph, capture_maturity, growth_stage,
};
pub use classifier::{Classification, ClassifyInput, LocalClassifier};
pub use decisions::{
    DecisionCandidateNeighbor, DecisionEngine, DecisionImage, DecisionInput, DecisionOutcome,
    DecisionThresholds, DecisionsWire, FallbackDecisionEngine, GenericDecisionAnswers,
    GenericDecisionQuestion, GenericDecisionsClient, GenericQuestionKind, IMAGE_CATEGORIES,
    LocalDecisionsEngine, RemoteDecisionsEngine, build_decision_engine,
    build_decision_engine_with_env, split_group_choice, validate_endpoint,
};
#[cfg(target_os = "macos")]
pub use embed::AppleContextualEmbedder;
pub use embed::{
    APPLE_MODEL_ID, Embedder, EmbeddingFields, OpenAiCompatEmbedder, SemanticEngine,
    build_embedder, embedding_text_and_hash,
};
pub use enrich::{
    CaptionSegment, EnrichOptions, EnrichedContent, YouTubeCaptionOutcome, YouTubeCaptions,
    enrich_url, enrich_url_with, fetch_youtube_captions_on_demand, format_transcript,
    format_transcript_checked, is_youtube_url, preview_url, youtube_video_id,
};
pub use grouping::{
    UngroupedVector, build_group_naming_prompt, clamp_min_cluster_size, cluster_ungrouped,
    default_similarity_floor, group_name_collides, match_existing_group,
    sanitize_generated_group_name, suggest_local_group_name,
};
pub use pipeline::{
    CaptureOutcome, ENRICHMENT_DONE, ENRICHMENT_FAILED, ENRICHMENT_PENDING, MAX_AUTO_LINKS,
    SpaceError, ValidatedCapturePatch, analyze_capture_by_id, apply_auto_links,
    apply_capture_patch, apply_enrichment_to_item, apply_enrichment_to_request,
    capture_with_enrichment, capture_without_enrichment, classification_content, create_space,
    delete_capture_locked, delete_space, enrich_capture_by_id, enrichment_target, find_duplicate,
    initial_capture_type, link_capture, needs_enrichment_sweep, resolve_link_target,
    unlink_capture, update_capture, update_loaded_capture, validate_capture_patch,
};
pub use pool::{BrainPool, BrainReadGuard, BrainWriteGuard};
pub use relink::{AUTO_LINK_RULE_VERSION, RelinkReport, relink_automatic, relink_is_current};
pub use review::{FactReview, Overlap, OverlapReason, ReviewOptions};
pub use similarity::CenteredLibrary;
pub use sqlite::{BrainIndex, CaptureFilter, PendingEmbedding, ReindexReport, SemanticQuery};
pub use vault_store::{PatchError, PatchOutcome, SyncIndexDelta, VaultStore};
