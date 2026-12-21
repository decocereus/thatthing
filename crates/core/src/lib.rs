pub mod adapters;
pub mod agent_rules;
pub mod captures;
pub mod claude_hook;
pub mod config;
pub mod facts;
pub mod focus;
pub mod focus_hooks;
pub mod fs_util;
pub mod history;
pub mod keychain;
pub mod profile;
pub mod profile_draft;
pub mod remote_clients;
pub mod remote_vault;
pub mod secrets;
pub mod sensitive;

pub use adapters::{
    McpRegistration, McpUnregistration, SharedMcpHostReport, harness_detected, register_mcp,
    register_mcp_all, scan_machine, scan_machine_with_home, scan_shared_mcp_hosts,
    scan_shared_mcp_hosts_with_home, unregister_mcp,
};
pub use agent_rules::{
    RULES_END, RULES_START, RULES_TEXT, install_rules, parse_rules_harnesses, remove_rules,
    rules_file, rules_status, strip_rules_block,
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
pub use claude_hook::{
    claude_hook_command, claude_hook_status, claude_settings_path, install_claude_hook,
    remove_claude_hook,
};
pub use config::{
    ConfigFileLock, VaultPaths, default_spaces, default_vault_dir, init_vault, load_config,
    load_or_init_config, lock_config, save_config,
};
pub use facts::{FACT_CONFIDENCE, fact_day, merge_fact, normalize_fact};
pub use focus::{
    DirectiveSpec, FOCUS_CONFIG_FILE, FOCUS_DB_FILE, FOCUS_DIR_NAME, FOCUS_EVENTS_DIR_NAME,
    INTERNAL_RUN_ENV, MAX_SNIPPET_CHARS, TurnDecision, TurnEvalInput, active_focus_config_path,
    append_synced_focus_event, build_directive, canonical_repo_id, ensure_focus_dir, evaluate_turn,
    extract_antigravity_user_request, focus_config_path, focus_db_path, focus_dir, glob_matches,
    load_focus_config, local_day_key_at, pass_covers, repo_matches_any, save_focus_config,
    scrub_snippet, synced_focus_config_path, synced_focus_dir, synced_focus_events_dir,
};
pub use focus_hooks::{
    FOCUS_HOOK_MARKER, focus_hook_command, focus_hook_settings_path, focus_hooks_status,
    install_focus_hooks, parse_focus_hook_harnesses, remove_focus_hooks,
};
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
pub use profile_draft::{
    PROFILE_SECTIONS, SourceText, assemble_profile_draft, build_profile_draft_prompt,
    discover_profile_sources, parse_agent_profile_draft, project_suggestions_from_profile,
    read_profile_sources, render_profile_draft,
};
pub use remote_clients::{
    REMOTE_CLIENT_HEADER, RemoteClient, SHARED_REMOTE_CLIENT, create_remote_client,
    list_remote_clients, record_remote_client, remote_client_for_token, revoke_remote_client,
    rotate_remote_client,
};
pub use remote_vault::{
    DAEMON_TOKEN_ENV, DAEMON_URL_ENV, REMOTE_CONFIG_ENV, RemoteVaultConfig, active_remote_vault,
    clear_remote_vault_config, default_device_label, load_remote_vault_config,
    remote_vault_config_path, save_remote_vault_config,
};
pub use secrets::{is_secret_key_name, looks_like_secret_value, scrub_mcp_server};
pub use sensitive::find_sensitive;
