pub mod adapters;
pub mod captures;
pub mod config;
pub mod secrets;

pub use adapters::{
    CustomAdapterSpec, ReconcileAction, ReconcilePlan, apply_reconcile_plan, plan_reconcile,
    register_engram_mcp, scan_machine, scan_machine_with_home,
};
pub use captures::{
    detect_capture_type, extract_url_from_content, list_captures, parse_capture_markdown,
    read_capture_by_id, render_capture_markdown, save_capture_item, write_capture,
};
pub use config::{
    default_spaces, default_vault_dir, init_vault, load_config, load_or_init_config, save_config,
    VaultPaths,
};
pub use secrets::{is_secret_key_name, scrub_mcp_server};
