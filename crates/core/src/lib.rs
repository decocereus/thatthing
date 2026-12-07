pub mod adapters;
pub mod captures;
pub mod config;
pub mod secrets;

pub use adapters::{
    CustomAdapterSpec, ReconcileAction, ReconcilePlan, apply_reconcile_plan, plan_reconcile,
    register_engram_mcp, register_engram_mcp_all, scan_machine, scan_machine_with_home,
};
pub use captures::{
    count_words, delete_capture_by_id, derive_summary, detect_capture_type, extract_domain,
    extract_url_from_content, first_sentences, list_captures, load_capture_file,
    normalize_url_for_dedup, parse_capture_markdown, read_capture_by_id, refresh_derived_metadata,
    render_capture_markdown, sanitize_attachment_ext, save_capture_item, slugify, split_intent_hashtags,
    write_capture,
};
pub use config::{
    default_spaces, default_vault_dir, init_vault, load_config, load_or_init_config, save_config,
    VaultPaths,
};
pub use secrets::{is_secret_key_name, scrub_mcp_server};
