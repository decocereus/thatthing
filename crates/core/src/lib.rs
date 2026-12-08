pub mod adapters;
pub mod captures;
pub mod config;
pub mod keychain;
pub mod profile;
pub mod secrets;

pub use adapters::{
    CustomAdapterSpec, ReconcileAction, ReconcilePlan, apply_reconcile_plan, plan_reconcile,
    register_engram_mcp, register_engram_mcp_all, scan_machine, scan_machine_with_home,
    unregister_engram_mcp, McpUnregistration,
};
pub use captures::{
    capture_write_lock, clean_ocr_text, count_words, delete_capture_by_id, derive_summary,
    derive_title, detect_capture_type, extract_domain, extract_url_from_content, first_sentences,
    has_ocr_section, is_auxiliary_capture_file, list_captures, load_capture_file, merge_links,
    merge_ocr_text, normalize_group_path, normalize_media_category, normalize_url_for_dedup, parse_capture_markdown, read_capture_by_id,
    refresh_derived_metadata, remove_capture_files_unlocked, remove_link, render_capture_markdown,
    sanitize_attachment_ext, sanitize_link, save_capture_item, slugify, split_intent_hashtags, write_capture,
    write_capture_with_status, OCR_HEADING,
};
pub use config::{
    default_spaces, default_vault_dir, init_vault, load_config, load_or_init_config, lock_config,
    save_config, ConfigFileLock, VaultPaths,
};
pub use keychain::{
    delete_sync_token, load_sync_token, resolve_sync_token, store_sync_token, SecretStore, KEYCHAIN_BACKEND_ENV,
};
pub use profile::{
    append_profile_section, load_profile, lock_profile, save_profile, save_profile_checked,
    ProfileFileLock, ProfileSnapshot, ProfileWriteOutcome, DEFAULT_PROFILE_TEMPLATE,
    HARNESS_PROFILE_SNIPPET, MAX_PROFILE_BYTES, PROFILE_INTERVIEW_PROMPT_V1,
    PROFILE_INTERVIEW_VERSION,
};
pub use secrets::{is_secret_key_name, scrub_mcp_server};
