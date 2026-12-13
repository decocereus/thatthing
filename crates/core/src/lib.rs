pub mod adapters;
pub mod captures;
pub mod config;
pub mod facts;
pub mod fs_util;
pub mod history;
pub mod keychain;
pub mod profile;
pub mod remote_clients;
pub mod secrets;
pub mod sensitive;

pub use adapters::{
    McpRegistration, McpUnregistration, register_engram_mcp, register_engram_mcp_all, scan_machine,
    scan_machine_with_home, unregister_engram_mcp,
};
pub use captures::{
    CaptureScan, CaptureScanIssue, CaptureScanIssueKind, MAX_ATTACHMENT_BYTES, capture_write_lock,
    clean_ocr_text, clean_summary, count_words, derive_summary, derive_title, detect_capture_type,
    extract_domain, extract_url_from_content, first_sentences, is_auxiliary_capture_file,
    is_link_capture, list_captures, load_capture_file, merge_links, merge_ocr_text,
    normalize_capture_key, normalize_group_path, normalize_media_category, normalize_tags,
    normalize_url_for_dedup, parse_capture_markdown, read_capture_at, read_capture_by_id,
    refresh_derived_metadata, remove_capture_files_unlocked, remove_link, render_capture_markdown,
    sanitize_attachment_ext, sanitize_link, save_capture_item, scan_captures, slugify,
    split_intent_hashtags, synced_content_hash, write_capture, write_capture_with_status,
};
pub use config::{
    ConfigFileLock, VaultPaths, default_spaces, default_vault_dir, init_vault, load_config,
    load_or_init_config, lock_config, save_config,
};
pub use facts::{FACT_CONFIDENCE, fact_day, merge_fact, normalize_fact};
pub use fs_util::{
    FileLock, SymlinkPolicy, atomic_write, collapse_whitespace, truncate_chars, validate_http_url,
};
pub use history::{Version, capture_history_dir, find_version, list_versions, record_version};
pub use keychain::SecretStore;
pub use profile::{
    DEFAULT_PROFILE_TEMPLATE, HARNESS_PROFILE_SNIPPET, MAX_PROFILE_BYTES, PROFILE_EXPORT_PROMPT_V1,
    PROFILE_EXPORT_VERSION, PROFILE_INTERVIEW_PROMPT_V1, PROFILE_INTERVIEW_VERSION, ProfileEdit,
    ProfileFileLock, ProfileSnapshot, ProfileWriteOutcome, edit_profile, load_profile,
    lock_profile, profile_versions,
};
pub use remote_clients::{
    REMOTE_CLIENT_HEADER, RemoteClient, SHARED_REMOTE_CLIENT, create_remote_client,
    list_remote_clients, record_remote_client, remote_client_for_token, revoke_remote_client,
    rotate_remote_client,
};
pub use secrets::{is_secret_key_name, looks_like_secret_value, scrub_mcp_server};
pub use sensitive::find_sensitive;
