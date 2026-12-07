use anyhow::{Context, Result};
use axum::{
    extract::{Path as AxPath, Query, Request, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    middleware::{self, Next},
    response::{
        sse::{Event, KeepAlive, Sse},
        IntoResponse, Response,
    },
    routing::{get, post},
    Json, Router,
};
use futures_util::stream;
use std::convert::Infallible;
use uuid::Uuid;
use clap::{Parser, Subcommand};
use engram_core::{
    apply_reconcile_plan, default_vault_dir, extract_domain,
    extract_url_from_content, init_vault, list_captures, load_or_init_config,
    parse_capture_markdown, plan_reconcile, read_capture_by_id, register_engram_mcp,
    register_engram_mcp_all, save_capture_item, save_config, scan_machine, slugify, VaultPaths,
};
use engram_core::adapters::McpRegistration;
use engram_crypto::VaultKey;
use engram_index::{
    apply_enrichment_to_item, build_classifier, capture_with_enrichment,
    capture_without_enrichment, enrich_capture_by_id, enrich_url, enrichment_target,
    initial_capture_type, preview_url, update_capture, update_loaded_capture, BrainIndex,
    CaptureFilter, ClassifyInput, LocalClassifier, ENRICHMENT_PENDING,
};
use engram_mcp::{apply_capture_edits, McpServer};
use engram_protocol::{
    CaptureItem, CaptureRequest, CaptureType, DaemonStatus, HarnessId, PreviewRequest,
    PreviewResponse, SearchHit, SourceMountConfig, SpaceCount, SpaceDef,
};
use engram_sync::SyncEngine;
use serde::Deserialize;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::{Mutex, Semaphore};
use tower_http::cors::CorsLayer;

#[derive(Parser)]
#[command(
    name = "engram",
    version,
    about = "Engram — your local-first Second Brain, connected to every AI app on your Mac"
)]
struct Cli {
    /// Path to your Engram vault folder (defaults to ~/Engram or $ENGRAM_VAULT)
    #[arg(long, global = true, env = "ENGRAM_VAULT")]
    vault: Option<PathBuf>,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Initialize an Engram vault folder and optionally mount existing external repos (e.g. agent-toolkit)
    Init {
        /// External source folders/repos to mount non-destructively (repeatable)
        #[arg(long = "mount")]
        mounts: Vec<String>,
    },
    /// Scan connected AI harnesses (Claude Code, Codex, OpenCode, Antigravity) for skills, rules, MCPs, and drift
    Scan {
        #[arg(long)]
        json: bool,
    },
    /// Show vault, Brain, and sync status summary
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Reconcile managed skills and rules into enabled harnesses (dry-run unless --apply is passed)
    SyncHarnesses {
        #[arg(long)]
        apply: bool,
    },
    /// Connect the `engram mcp` server to one or all installed AI apps (alias: `connect`)
    #[command(visible_alias = "connect")]
    RegisterMcp {
        /// claude-desktop, claude-code, cursor, codex, windsurf, opencode, antigravity, or all
        #[arg(default_value = "all")]
        harness: String,
    },
    /// Capture a link, video, tweet, screenshot, or note with intent into your Second Brain
    Capture {
        /// URL, quote, or note content
        content: String,
        /// Why you saved this / when agents should surface it
        #[arg(short, long, default_value = "")]
        intent: String,
        #[arg(short, long)]
        title: Option<String>,
        #[arg(short, long)]
        space: Option<String>,
        #[arg(long = "type")]
        capture_type: Option<String>,
        #[arg(long)]
        url: Option<String>,
        #[arg(long)]
        file: Option<String>,
        #[arg(long = "tag")]
        tags: Vec<String>,
        /// Save instantly without fetching link metadata/transcripts
        #[arg(long)]
        no_enrich: bool,
        #[arg(long)]
        json: bool,
    },
    /// Search your Second Brain (hybrid FTS + fuzzy local search)
    Search {
        query: String,
        #[arg(short, long)]
        space: Option<String>,
        #[arg(long = "type")]
        capture_type: Option<String>,
        /// Only pinned captures
        #[arg(long)]
        pinned: bool,
        #[arg(short, long, default_value_t = 10)]
        limit: usize,
        #[arg(long)]
        json: bool,
    },
    /// Read a full capture by ID (or unique prefix)
    Get {
        id: String,
        #[arg(long)]
        json: bool,
    },
    /// List Spaces and capture counts
    Spaces {
        #[arg(long)]
        json: bool,
    },
    /// Rebuild the local SQLite index from markdown files on disk
    Reindex,
    /// Fetch tweet/article/video text for existing bare-URL captures (and optionally re-classify inbox items)
    Enrich {
        #[arg(long)]
        reclassify: bool,
    },
    /// Run the fast stdio MCP server (used by Claude Code, Codex, OpenCode, Antigravity, T3 Code)
    Mcp,
    /// Print or generate a bearer token for securing the Streamable HTTP `/mcp` endpoint (e.g. for Grok Bot via tunnel)
    McpToken {
        #[arg(long)]
        rotate: bool,
    },
    /// Connect this device to an Engram sync server
    Login {
        #[arg(long, default_value = "http://127.0.0.1:47890")]
        server: String,
        /// Existing vault ID to join from another device (omit to create a new vault)
        #[arg(long)]
        vault_id: Option<String>,
    },
    /// Run a one-shot E2EE pull/push sync cycle
    Sync {
        #[arg(long, env = "ENGRAM_PASSPHRASE")]
        passphrase: String,
    },
    /// Run the local background daemon + HTTP API (used by the SwiftUI Mac app & Linux VPS background sync)
    Daemon {
        #[arg(long, default_value = "127.0.0.1:47821")]
        bind: String,
        #[arg(long, env = "ENGRAM_PASSPHRASE")]
        passphrase: Option<String>,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "engram=info".into()),
        )
        .init();

    let cli = Cli::parse();
    let vault_root = cli.vault.unwrap_or_else(default_vault_dir);

    match cli.command {
        Commands::Init { mounts } => {
            let mount_cfgs: Vec<SourceMountConfig> = mounts
                .into_iter()
                .enumerate()
                .map(|(i, path)| {
                    let name = PathBuf::from(&path)
                        .file_name()
                        .and_then(|n| n.to_str())
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| format!("source-{i}"));
                    SourceMountConfig {
                        name,
                        path,
                        kind: "skills_repo".into(),
                        enabled: true,
                    }
                })
                .collect();
            let cfg = init_vault(&vault_root, mount_cfgs)?;
            println!("Initialized Engram vault at {}", cfg.vault_dir);
            println!("  device_id: {}", cfg.device_id);
            println!("  spaces:    {}", cfg.spaces.len());
            println!("  mounts:    {}", cfg.sources.len());
        }
        Commands::Scan { json } => {
            let paths = VaultPaths::from_root(&vault_root);
            let report = scan_machine(paths.config_file.exists().then_some(&paths))?;
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                print_scan_report(&report);
            }
        }
        Commands::Status { json } => {
            let (paths, cfg) = load_or_init_config(&vault_root)?;
            let idx = BrainIndex::open(&paths.index_db)?;
            if idx.count()? == 0 {
                let _ = idx.reindex_from_vault(&paths);
            }
            let status = build_status(&paths, &cfg, &idx);
            if json {
                println!("{}", serde_json::to_string_pretty(&status)?);
            } else {
                println!("Engram v{}", status.version);
                println!("  Vault:    {}", status.vault_dir);
                println!("  Device:   {} ({})", status.device_name, status.device_id);
                println!("  Captures: {} ({} pinned)", status.capture_count, status.pinned_count);
                println!(
                    "  Sync:     {} (rev {}, {} pending)",
                    if status.sync.enabled {
                        status.sync.server_url.as_deref().unwrap_or("enabled")
                    } else {
                        "local-only"
                    },
                    status.sync.last_synced_rev,
                    status.sync.pending_changes
                );
            }
        }
        Commands::SyncHarnesses { apply } => {
            let (paths, cfg) = load_or_init_config(&vault_root)?;
            let home = dirs::home_dir().context("could not find home dir")?;
            let plan = plan_reconcile(&home, &paths, &cfg)?;
            if plan.actions.is_empty() {
                println!("All enabled harnesses are already reconciled.");
                return Ok(());
            }
            for a in &plan.actions {
                println!(
                    "[{:>12}] {:<14} {}  ({})",
                    a.harness.as_str(),
                    a.kind,
                    a.target_path,
                    a.reason
                );
            }
            if apply {
                let n = apply_reconcile_plan(&plan)?;
                println!("\nApplied {n} link(s).");
            } else {
                println!("\nDry run only. Re-run with `--apply` to create symlinks.");
            }
        }
        Commands::RegisterMcp { harness } => {
            let (paths, _cfg) = load_or_init_config(&vault_root)?;
            let home = dirs::home_dir().context("could not find home dir")?;
            let bin = std::env::current_exe()?
                .to_string_lossy()
                .to_string();
            let results = connect_harnesses(&home, &harness, &bin, &paths.root.to_string_lossy());
            if results.is_empty() {
                println!("No supported AI apps detected. Install one (Claude Desktop, Cursor, …) or name it explicitly, e.g. `engram connect cursor`.");
            }
            for r in results {
                match (&r.file, &r.error) {
                    (Some(f), _) => println!("Connected Engram to {} ({f})", r.display_name),
                    (None, Some(e)) => eprintln!("Skipped {}: {e}", r.display_name),
                    _ => {}
                }
            }
        }
        Commands::Capture {
            content,
            intent,
            title,
            space,
            capture_type,
            url,
            file,
            tags,
            no_enrich,
            json,
        } => {
            let item = perform_capture(
                &vault_root,
                CaptureRequest {
                    content,
                    intent,
                    title,
                    source_url: url,
                    space,
                    capture_type: capture_type.as_deref().map(CaptureType::parse),
                    tags,
                    attachment_path: file,
                    skip_enrich: no_enrich,
                    ..Default::default()
                },
            )
            .await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&item)?);
            } else {
                println!(
                    "Saved [{}] -> space:`{}` ({:.0}% conf) {}",
                    item.frontmatter.capture_type.as_str(),
                    item.frontmatter.space,
                    item.frontmatter.confidence * 100.0,
                    item.frontmatter.id
                );
                println!("  Title:  {}", item.frontmatter.title);
                if !item.frontmatter.intent.is_empty() {
                    println!("  Intent: {}", item.frontmatter.intent);
                }
                println!("  File:   {}", item.rel_path);
            }
        }
        Commands::Search {
            query,
            space,
            capture_type,
            pinned,
            limit,
            json,
        } => {
            let (paths, _cfg) = load_or_init_config(&vault_root)?;
            let idx = BrainIndex::open(&paths.index_db)?;
            if idx.count()? == 0 {
                let _ = idx.reindex_from_vault(&paths);
            }
            let hits = idx.search_filtered(
                &query,
                &CaptureFilter {
                    space,
                    capture_type,
                    pinned_only: pinned,
                    limit,
                    ..Default::default()
                },
            )?;
            if json {
                println!("{}", serde_json::to_string_pretty(&hits)?);
            } else if hits.is_empty() {
                println!("No matches for \"{query}\".");
            } else {
                for h in hits {
                    println!(
                        "{}  [{} | {}]  {}",
                        &h.id[..10.min(h.id.len())],
                        h.space,
                        h.capture_type.as_str(),
                        h.title
                    );
                    if !h.intent.is_empty() {
                        println!("    intent: {}", h.intent);
                    }
                    if let Some(u) = &h.source_url {
                        println!("    url:    {u}");
                    }
                }
            }
        }
        Commands::Get { id, json } => {
            let (paths, _cfg) = load_or_init_config(&vault_root)?;
            let item = read_capture_by_id(&paths, &id)?
                .with_context(|| format!("capture not found: {id}"))?;
            if json {
                println!("{}", serde_json::to_string_pretty(&item)?);
            } else {
                println!("ID:      {}", item.frontmatter.id);
                println!("Title:   {}", item.frontmatter.title);
                println!("Space:   {}", item.frontmatter.space);
                println!("Type:    {}", item.frontmatter.capture_type.as_str());
                println!("Intent:  {}", item.frontmatter.intent);
                if let Some(u) = &item.frontmatter.source_url {
                    println!("URL:     {u}");
                }
                if !item.frontmatter.tags.is_empty() {
                    println!("Tags:    {}", item.frontmatter.tags.join(", "));
                }
                println!("\n{}", item.body);
            }
        }
        Commands::Spaces { json } => {
            let (paths, cfg) = load_or_init_config(&vault_root)?;
            let idx = BrainIndex::open(&paths.index_db)?;
            if idx.count()? == 0 {
                let _ = idx.reindex_from_vault(&paths);
            }
            let counts = idx.space_counts(&cfg.spaces)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&counts)?);
            } else {
                for sp in counts {
                    println!("{:<16} {:>4}  {}", sp.slug, sp.count, sp.name);
                }
            }
        }
        Commands::Reindex => {
            let (paths, _cfg) = load_or_init_config(&vault_root)?;
            let idx = BrainIndex::open(&paths.index_db)?;
            let n = idx.reindex_from_vault(&paths)?;
            println!("Reindexed {n} capture(s) into {}", paths.index_db.display());
        }
        Commands::Enrich { reclassify } => {
            let (paths, cfg) = load_or_init_config(&vault_root)?;
            let idx = BrainIndex::open(&paths.index_db)?;
            let cls = build_classifier(&cfg.classifier);
            let mut updated = 0usize;
            for mut item in list_captures(&paths)? {
                let Some(url) = item.frontmatter.source_url.clone() else {
                    continue;
                };
                let body_is_bare_url = item.body.trim() == url.trim() || item.body.trim().len() < 120;
                let has_legacy_header = item.body.starts_with("Author:")
                    || item.body.starts_with("Video:")
                    || item.frontmatter.author.is_none();
                if !body_is_bare_url && !has_legacy_header && !(reclassify && item.frontmatter.space == "inbox") {
                    continue;
                }
                let enriched = enrich_url(&url, &item.frontmatter.capture_type).await;
                let mut changed = apply_enrichment_to_item(&mut item, enriched);
                if reclassify && (item.frontmatter.space == "inbox" || changed) {
                    if let Ok(res) = cls
                        .classify(&ClassifyInput {
                            content: item.body.clone(),
                            intent: item.frontmatter.intent.clone(),
                            title: Some(item.frontmatter.title.clone()),
                            source_url: Some(url.clone()),
                            capture_type: item.frontmatter.capture_type.clone(),
                            spaces: cfg.spaces.clone(),
                        })
                        .await
                    {
                        if item.frontmatter.space == "inbox" && res.space != "inbox" {
                            item.frontmatter.space = res.space;
                            item.frontmatter.confidence = res.confidence;
                            changed = true;
                        } else if item.frontmatter.confidence == 0.0 && res.confidence > 0.0 {
                            item.frontmatter.confidence = res.confidence;
                            changed = true;
                        }
                        for tag in res.tags {
                            if !item.frontmatter.tags.contains(&tag) {
                                item.frontmatter.tags.push(tag);
                                changed = true;
                            }
                        }
                    }
                }
                if changed {
                    save_capture_item(&paths, &item)?;
                    idx.upsert_capture(&item)?;
                    updated += 1;
                    println!(
                        "Enriched [{}] -> space:`{}` author:{:?} ({} chars): {}",
                        item.frontmatter.capture_type.as_str(),
                        item.frontmatter.space,
                        item.frontmatter.author,
                        item.body.len(),
                        item.frontmatter.title
                    );
                }
            }
            println!("Enriched {updated} capture(s).");
        }
        Commands::Mcp => {
            let server = McpServer::new(vault_root);
            server.run_stdio().await?;
        }
        Commands::McpToken { rotate } => {
            let (paths, mut cfg) = load_or_init_config(&vault_root)?;
            if rotate || cfg.mcp_http_token.is_none() {
                let tok = format!("eng_mcp_{}", Uuid::new_v4().simple());
                cfg.mcp_http_token = Some(tok);
                save_config(&paths, &cfg)?;
            }
            println!("{}", cfg.mcp_http_token.unwrap_or_default());
        }
        Commands::Login { server, vault_id } => {
            let (paths, mut cfg) = load_or_init_config(&vault_root)?;
            let engine = SyncEngine::new(paths);
            let reg = engine
                .register_device(&mut cfg, &server, vault_id)
                .await?;
            println!("Connected device to {server}");
            println!("  vault_id:   {}", reg.vault_id);
            println!("  latest_rev: {}", reg.latest_rev);
            println!("  next step:  run `engram sync --passphrase <your-passphrase>`");
        }
        Commands::Sync { passphrase } => {
            let (paths, cfg) = load_or_init_config(&vault_root)?;
            let salt = cfg
                .sync
                .key_salt_b64
                .as_deref()
                .context("vault key salt missing (run `engram login` first)")?;
            let key = VaultKey::derive_from_passphrase(&passphrase, salt)?;
            let engine = SyncEngine::new(paths);
            let rep = engine.sync_once(&cfg, &key).await?;
            println!(
                "Synced vault (rev {}): pulled {}, pushed {}, conflicts {}",
                rep.latest_rev,
                rep.pulled,
                rep.pushed,
                rep.conflicts.len()
            );
        }
        Commands::Daemon { bind, passphrase } => {
            run_daemon(vault_root, &bind, passphrase).await?;
        }
    }

    Ok(())
}

async fn perform_capture(vault_root: &PathBuf, req: CaptureRequest) -> Result<CaptureItem> {
    let (paths, cfg) = load_or_init_config(vault_root)?;
    Ok(capture_with_enrichment(&paths, &cfg, req).await?.item)
}

fn build_status(paths: &VaultPaths, cfg: &engram_protocol::EngramConfig, idx: &BrainIndex) -> DaemonStatus {
    let sync = SyncEngine::new(paths.clone());
    DaemonStatus {
        version: env!("CARGO_PKG_VERSION").into(),
        vault_dir: cfg.vault_dir.clone(),
        device_id: cfg.device_id.clone(),
        device_name: cfg.device_name.clone(),
        capture_count: idx.count().unwrap_or(0),
        space_counts: idx.space_counts(&cfg.spaces).unwrap_or_default(),
        sync: sync.status_summary(cfg),
        pinned_count: idx.pinned_count().unwrap_or(0),
        type_counts: idx.type_counts().unwrap_or_default(),
    }
}

/// Register Engram's MCP server in one harness, or every installed one for `all`.
fn connect_harnesses(home: &std::path::Path, harness: &str, bin: &str, vault_dir: &str) -> Vec<McpRegistration> {
    if harness.trim().eq_ignore_ascii_case("all") {
        return register_engram_mcp_all(home, bin, vault_dir);
    }
    let h = HarnessId::parse(harness);
    let res = register_engram_mcp(home, &h, bin, vault_dir);
    vec![McpRegistration {
        display_name: h.display_name().to_string(),
        harness: h,
        file: res.as_ref().ok().map(|p| p.to_string_lossy().to_string()),
        error: res.err().map(|e| format!("{e:#}")),
    }]
}

fn print_scan_report(report: &engram_protocol::ScanReport) {
    println!("=== Engram Harness Scan ===");
    for h in &report.harnesses {
        let state = if h.detected { "DETECTED" } else { "not found" };
        println!("\n{} [{}]  ({})", h.display_name, state, h.root_dir);
        if !h.detected {
            continue;
        }
        if let Some(r) = &h.rules {
            let kind_str = match &r.kind {
                Some(engram_protocol::LinkKind::Symlink { target }) => format!("symlink -> {target}"),
                Some(engram_protocol::LinkKind::File) => "standalone file".into(),
                Some(engram_protocol::LinkKind::BrokenSymlink { target }) => {
                    format!("BROKEN symlink -> {target}")
                }
                _ => "missing".into(),
            };
            println!("  Rules:   {} ({})", r.path, kind_str);
        }
        println!("  Skills:  {}", h.skills.len());
        println!(
            "  MCPs:    {} ({})",
            h.mcps.len(),
            h.mcps
                .iter()
                .map(|m| m.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        );
        if !h.plugins.is_empty() {
            println!("  Plugins: {}", h.plugins.len());
        }
        for w in &h.warnings {
            println!("  Warn:    {w}");
        }
    }

    if !report.detected_sources.is_empty() {
        println!("\n=== Detected External Sources (Adoptable In-Place) ===");
        for src in &report.detected_sources {
            let refs: Vec<&str> = src.referenced_by.iter().map(|h| h.as_str()).collect();
            println!(
                "  {} [{}] — {} skill(s), linked by: {}",
                src.path,
                src.kind,
                src.skill_count,
                refs.join(", ")
            );
        }
    }

    if report.shared_agents_skills_count > 0 {
        println!(
            "\nShared ~/.agents/skills: {} skill(s)",
            report.shared_agents_skills_count
        );
    }

    let rules_drift = report.drift.iter().filter(|d| d.category == "rules").count();
    let skill_drift = report.drift.iter().filter(|d| d.category == "skill").count();
    let mcp_drift = report.drift.iter().filter(|d| d.category == "mcp").count();
    println!(
        "\n=== Drift Summary ===\n  Rules: {rules_drift} | Skills: {skill_drift} | MCPs: {mcp_drift}"
    );
    for d in report.drift.iter().filter(|d| d.category != "skill").take(15) {
        let missing: Vec<&str> = d.missing_in.iter().map(|h| h.as_str()).collect();
        println!("  [{}] {}: {} (missing in: {})", d.category, d.name, d.detail, missing.join(", "));
    }
}

// ============================================================================
// Local Daemon HTTP API (consumed by the native SwiftUI Mac app)
// ============================================================================

/// Background URL enrichments allowed to run at once, so a bulk drop can't flood the machine.
const MAX_BACKGROUND_ENRICHMENTS: usize = 4;

#[derive(Clone)]
struct DaemonState {
    vault_root: PathBuf,
    vault_key: Arc<Mutex<Option<VaultKey>>>,
    enrich_slots: Arc<Semaphore>,
}

impl DaemonState {
    fn new(vault_root: PathBuf, vault_key: Option<VaultKey>) -> Self {
        Self {
            vault_root,
            vault_key: Arc::new(Mutex::new(vault_key)),
            enrich_slots: Arc::new(Semaphore::new(MAX_BACKGROUND_ENRICHMENTS)),
        }
    }

    /// Enrich a saved capture in the background, at most `MAX_BACKGROUND_ENRICHMENTS` at a time.
    fn spawn_enrichment(&self, id: String) {
        let slots = self.enrich_slots.clone();
        let vault_root = self.vault_root.clone();
        tokio::spawn(async move {
            let Ok(_slot) = slots.acquire_owned().await else {
                return;
            };
            let result = match load_or_init_config(&vault_root) {
                Ok((paths, cfg)) => {
                    // Skip if archived or already enriched while waiting for a semaphore slot.
                    match read_capture_by_id(&paths, &id) {
                        Ok(Some(item))
                            if item.frontmatter.status == "archived"
                                || item.frontmatter.enrichment_status.as_deref()
                                    != Some(ENRICHMENT_PENDING) =>
                        {
                            tracing::debug!(
                                "skipping queued enrichment of {id} (status={}, enrichment={:?})",
                                item.frontmatter.status,
                                item.frontmatter.enrichment_status
                            );
                            return;
                        }
                        Ok(None) => return,
                        Ok(Some(_)) => enrich_capture_by_id(&paths, &cfg, &id).await,
                        Err(e) => Err(e),
                    }
                }
                Err(e) => Err(e),
            };
            match result {
                Ok(Some(item)) => tracing::debug!(
                    "background enrichment of {id}: {:?}",
                    item.frontmatter.enrichment_status
                ),
                Ok(None) => tracing::debug!("capture {id} was deleted before enrichment finished"),
                Err(e) => tracing::warn!("background enrichment of {id} failed: {e:#}"),
            }
        });
    }
}

async fn run_daemon(vault_root: PathBuf, bind: &str, passphrase: Option<String>) -> Result<()> {
    let (paths, cfg) = load_or_init_config(&vault_root)?;
    let idx = BrainIndex::open(&paths.index_db)?;
    let _ = idx.reindex_from_vault(&paths);

    let initial_key = match (passphrase, cfg.sync.key_salt_b64.as_deref()) {
        (Some(pass), Some(salt)) if !pass.is_empty() => {
            VaultKey::derive_from_passphrase(&pass, salt).ok()
        }
        _ => None,
    };

    let state = DaemonState::new(vault_root.clone(), initial_key);

    // Finish enrichments a previous daemon run left pending (skipping archived items).
    for item in list_captures(&paths)? {
        if item.frontmatter.status != "archived"
            && item.frontmatter.enrichment_status.as_deref() == Some(ENRICHMENT_PENDING)
        {
            state.spawn_enrichment(item.frontmatter.id);
        }
    }

    // Keep the SQLite index live when captures are edited outside Engram (Obsidian, editors, sync).
    match spawn_capture_watcher(paths.clone()) {
        Ok(_) => tracing::info!("watching {} for external edits", paths.captures_dir.display()),
        Err(e) => tracing::warn!("capture watcher disabled: {e:#}"),
    }

    // Background periodic sync loop when sync + passphrase are enabled
    let bg_state = state.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(15));
        loop {
            interval.tick().await;
            let key_opt = bg_state.vault_key.lock().await.clone();
            if let Some(key) = key_opt {
                if let Ok((paths, cfg)) = load_or_init_config(&bg_state.vault_root) {
                    if cfg.sync.enabled {
                        let engine = SyncEngine::new(paths);
                        if let Err(e) = engine.sync_once(&cfg, &key).await {
                            tracing::warn!("background sync error: {e}");
                        }
                    }
                }
            }
        }
    });

    let app = build_app(state);
    let addr: SocketAddr = bind.parse()?;
    let listener = tokio::net::TcpListener::bind(addr).await?;
    tracing::info!("Engram daemon listening on http://{addr} (vault: {})", vault_root.display());
    axum::serve(listener, app).await?;
    Ok(())
}

fn local_api_router() -> Router<DaemonState> {
    Router::new()
        .route("/api/health", get(|| async { Json(serde_json::json!({"ok": true})) }))
        .route("/api/status", get(api_status))
        .route("/api/scan", get(api_scan))
        .route("/api/spaces", get(api_spaces).post(api_add_space))
        .route("/api/spaces/{slug}", axum::routing::delete(api_delete_space))
        .route("/api/captures", get(api_captures))
        .route(
            "/api/captures/{id}",
            get(api_get_capture).patch(api_patch_capture).delete(api_delete_capture),
        )
        .route("/api/captures/{id}/enrich", post(api_enrich_capture))
        .route("/api/search", get(api_search))
        .route("/api/capture", post(api_capture))
        .route("/api/preview", post(api_preview))
        .route("/api/attachments/{filename}", get(api_attachment))
        .route("/api/sync", post(api_sync))
        .route("/api/harnesses/reconcile", post(api_reconcile))
        .route("/api/harnesses/register-mcp", post(api_register_mcp))
        .route("/api/mounts", post(api_add_mount))
        .layer(middleware::from_fn(require_localhost_host))
}

fn build_app(state: DaemonState) -> Router {
    Router::new()
        .merge(local_api_router())
        // Streamable HTTP MCP endpoint (for Grok Bot, Cursor, Claude/Codex HTTP, remote boxes)
        .route("/mcp", post(mcp_http_post).get(mcp_http_get).delete(mcp_http_delete))
        .layer(CorsLayer::permissive())
        .with_state(state)
}

// ----------------------------------------------------------------------------
// Live filesystem watcher
// ----------------------------------------------------------------------------

/// Watch `<vault>/captures/` and upsert/remove index rows for externally changed `.md` files.
/// The returned debouncer must stay alive; it is leaked into a dedicated thread.
fn spawn_capture_watcher(paths: VaultPaths) -> Result<()> {
    use notify_debouncer_mini::{new_debouncer, notify::RecursiveMode};

    std::fs::create_dir_all(&paths.captures_dir)?;
    let (tx, rx) = std::sync::mpsc::channel();
    let mut debouncer = new_debouncer(std::time::Duration::from_millis(400), tx)?;
    debouncer
        .watcher()
        .watch(&paths.captures_dir, RecursiveMode::Recursive)?;

    std::thread::Builder::new()
        .name("engram-capture-watcher".into())
        .spawn(move || {
            let _keep_alive = debouncer;
            let idx = match BrainIndex::open(&paths.index_db) {
                Ok(i) => i,
                Err(e) => {
                    tracing::warn!("watcher could not open index: {e:#}");
                    return;
                }
            };
            for res in rx {
                match res {
                    Ok(events) => {
                        let mut seen = std::collections::BTreeSet::new();
                        for ev in events {
                            if seen.insert(ev.path.clone()) {
                                if let Err(e) = sync_capture_path(&paths, &idx, &ev.path) {
                                    tracing::debug!("watcher skipped {}: {e:#}", ev.path.display());
                                }
                            }
                        }
                    }
                    Err(e) => tracing::warn!("capture watcher error: {e:?}"),
                }
            }
        })?;
    Ok(())
}

/// Vault-relative path (`captures/...`) for an absolute path reported by the OS watcher.
fn vault_rel_path(paths: &VaultPaths, abs: &std::path::Path) -> Option<String> {
    let canon_root = std::fs::canonicalize(&paths.root).ok();
    let rel = abs
        .strip_prefix(&paths.root)
        .ok()
        .or_else(|| canon_root.as_ref().and_then(|r| abs.strip_prefix(r).ok()))?;
    Some(rel.to_string_lossy().replace('\\', "/"))
}

/// Reconcile one changed path into the index. Returns what happened, for logs/tests.
fn sync_capture_path(paths: &VaultPaths, idx: &BrainIndex, abs: &std::path::Path) -> Result<&'static str> {
    if abs.extension().and_then(|e| e.to_str()) != Some("md") {
        return Ok("ignored");
    }
    let Some(rel) = vault_rel_path(paths, abs) else {
        return Ok("ignored");
    };
    if !rel.starts_with("captures/") {
        return Ok("ignored");
    }
    if !abs.exists() {
        for old_id in idx.ids_for_rel_path(&rel)? {
            let _write = engram_core::capture_write_lock(&old_id);
            if !abs.exists() {
                idx.delete_capture(&old_id)?;
            }
        }
        return Ok("removed");
    }
    // Probe ID first, then re-read under that capture's write lock so we never overwrite newer
    // state from background enrichment/PATCH or resurrect a concurrently deleted capture.
    let probe_raw = std::fs::read_to_string(abs)?;
    let probe_item = parse_capture_markdown(&probe_raw, rel.clone())?;
    let _write = engram_core::capture_write_lock(&probe_item.frontmatter.id);
    if !abs.exists() {
        idx.delete_capture(&probe_item.frontmatter.id)?;
        return Ok("removed");
    }
    let raw = std::fs::read_to_string(abs)?;
    let item = parse_capture_markdown(&raw, rel.clone())?;
    // A file whose frontmatter id changed should not leave its old row behind.
    for old in idx.ids_for_rel_path(&rel)? {
        if old != item.frontmatter.id {
            idx.delete_capture(&old)?;
        }
    }
    idx.upsert_capture(&item)?;
    Ok("upserted")
}

// ----------------------------------------------------------------------------
// Handlers
// ----------------------------------------------------------------------------

/// JSON error body: `{ "error": "..." }`.
struct ApiError(StatusCode, String);

impl ApiError {
    fn new(code: StatusCode, msg: impl Into<String>) -> Self {
        Self(code, msg.into())
    }
    fn not_found(what: &str) -> Self {
        Self(StatusCode::NOT_FOUND, format!("{what} not found"))
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(serde_json::json!({ "error": self.1 }))).into_response()
    }
}

impl From<anyhow::Error> for ApiError {
    fn from(e: anyhow::Error) -> Self {
        Self(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}"))
    }
}

type ApiResult<T> = Result<Json<T>, ApiError>;

fn open_vault(st: &DaemonState) -> Result<(VaultPaths, engram_protocol::EngramConfig, BrainIndex), ApiError> {
    let (paths, cfg) = load_or_init_config(&st.vault_root)?;
    let idx = BrainIndex::open(&paths.index_db)?;
    Ok((paths, cfg, idx))
}

async fn require_localhost_host(req: Request, next: Next) -> Result<Response, StatusCode> {
    if let Some(host) = req.headers().get("host").and_then(|v| v.to_str().ok()) {
        let bare = if host.starts_with('[') {
            host.split(']').next().map(|h| format!("{h}]")).unwrap_or_default()
        } else {
            host.split(':').next().unwrap_or(host).to_string()
        };
        if bare != "127.0.0.1" && bare != "localhost" && bare != "[::1]" {
            return Err(StatusCode::FORBIDDEN);
        }
    }
    Ok(next.run(req).await)
}

async fn api_status(State(st): State<DaemonState>) -> ApiResult<DaemonStatus> {
    let (paths, cfg, idx) = open_vault(&st)?;
    Ok(Json(build_status(&paths, &cfg, &idx)))
}

async fn api_scan(State(st): State<DaemonState>) -> ApiResult<engram_protocol::ScanReport> {
    let paths = VaultPaths::from_root(&st.vault_root);
    let report = scan_machine(paths.config_file.exists().then_some(&paths))?;
    Ok(Json(report))
}

async fn api_spaces(State(st): State<DaemonState>) -> ApiResult<Vec<SpaceCount>> {
    let (_paths, cfg, idx) = open_vault(&st)?;
    Ok(Json(idx.space_counts(&cfg.spaces)?))
}

#[derive(Deserialize)]
struct SearchParams {
    #[serde(default)]
    q: String,
    space: Option<String>,
    #[serde(rename = "type")]
    capture_type: Option<String>,
    #[serde(default)]
    pinned: bool,
    #[serde(default)]
    include_archived: bool,
    /// `pinned` lists pinned captures first; anything else is newest-first.
    sort: Option<String>,
    #[serde(default = "default_limit")]
    limit: usize,
}
fn default_limit() -> usize {
    50
}

impl SearchParams {
    fn filter(&self) -> CaptureFilter {
        CaptureFilter {
            space: self.space.clone().filter(|s| !s.is_empty() && s != "all"),
            capture_type: self.capture_type.clone().filter(|s| !s.is_empty() && s != "all"),
            pinned_only: self.pinned,
            include_archived: self.include_archived,
            limit: self.limit,
            pinned_first: self.sort.as_deref() == Some("pinned"),
        }
    }
}

async fn api_captures(
    State(st): State<DaemonState>,
    Query(p): Query<SearchParams>,
) -> ApiResult<Vec<SearchHit>> {
    let (_paths, _cfg, idx) = open_vault(&st)?;
    Ok(Json(idx.list_filtered(&p.filter())?))
}

async fn api_search(
    State(st): State<DaemonState>,
    Query(p): Query<SearchParams>,
) -> ApiResult<Vec<SearchHit>> {
    let (_paths, _cfg, idx) = open_vault(&st)?;
    Ok(Json(idx.search_filtered(&p.q, &p.filter())?))
}

async fn api_get_capture(
    State(st): State<DaemonState>,
    AxPath(id): AxPath<String>,
) -> ApiResult<CaptureItem> {
    let (paths, _cfg) = load_or_init_config(&st.vault_root)?;
    let item = read_capture_by_id(&paths, &id)?.ok_or_else(|| ApiError::not_found("capture"))?;
    Ok(Json(item))
}

async fn api_patch_capture(
    State(st): State<DaemonState>,
    AxPath(id): AxPath<String>,
    Json(patch): Json<serde_json::Value>,
) -> ApiResult<CaptureItem> {
    if !patch.is_object() {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "expected a JSON object"));
    }
    let (paths, _cfg, idx) = open_vault(&st)?;
    let mut empty_title = false;
    let item = update_capture(&paths, &idx, &id, |item| {
        apply_capture_edits(item, &patch);
        empty_title = item.frontmatter.title.trim().is_empty();
        Ok(!empty_title)
    })?
    .ok_or_else(|| ApiError::not_found("capture"))?;
    if empty_title {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "title cannot be empty"));
    }
    Ok(Json(item))
}

async fn api_delete_capture(
    State(st): State<DaemonState>,
    AxPath(id): AxPath<String>,
) -> ApiResult<serde_json::Value> {
    let (paths, _cfg, idx) = open_vault(&st)?;
    let item = engram_index::delete_capture_locked(&paths, &idx, &id)?
        .ok_or_else(|| ApiError::not_found("capture"))?;
    Ok(Json(serde_json::json!({ "deleted": true, "id": item.frontmatter.id })))
}

async fn api_enrich_capture(
    State(st): State<DaemonState>,
    AxPath(id): AxPath<String>,
) -> ApiResult<CaptureItem> {
    let (paths, cfg) = load_or_init_config(&st.vault_root)?;
    let item = read_capture_by_id(&paths, &id)?.ok_or_else(|| ApiError::not_found("capture"))?;
    if item.frontmatter.source_url.as_deref().is_none_or(|u| u.trim().is_empty()) {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "capture has no source_url to enrich"));
    }
    let item = enrich_capture_by_id(&paths, &cfg, &item.frontmatter.id)
        .await?
        .ok_or_else(|| ApiError::not_found("capture"))?;
    Ok(Json(item))
}

async fn api_capture(
    State(st): State<DaemonState>,
    Json(req): Json<CaptureRequest>,
) -> ApiResult<CaptureItem> {
    if req.content.trim().is_empty()
        && req.intent.trim().is_empty()
        && req.source_url.as_deref().is_none_or(|u| u.trim().is_empty())
        && req.attachment_base64.is_none()
        && req.attachment_path.is_none()
    {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "nothing to capture"));
    }
    let (paths, cfg) = load_or_init_config(&st.vault_root)?;
    let background = req.async_enrich && enrichment_target(&req).is_some();
    let outcome = if background {
        capture_without_enrichment(&paths, &cfg, req)
    } else {
        capture_with_enrichment(&paths, &cfg, req).await
    }
    .map_err(|e| {
        let msg = format!("{e:#}");
        if msg.contains("base64") || msg.contains("too large") {
            ApiError::new(StatusCode::BAD_REQUEST, msg)
        } else {
            ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, msg)
        }
    })?;
    if outcome.item.frontmatter.enrichment_status.as_deref() == Some(ENRICHMENT_PENDING) {
        st.spawn_enrichment(outcome.item.frontmatter.id.clone());
    }
    Ok(Json(outcome.item))
}

/// Fast link preview for the capture sheet. Never fails on network problems.
async fn api_preview(
    State(st): State<DaemonState>,
    Json(req): Json<PreviewRequest>,
) -> ApiResult<PreviewResponse> {
    let url = extract_url_from_content(&req.url)
        .ok_or_else(|| ApiError::new(StatusCode::BAD_REQUEST, "url must be an http(s) URL"))?;
    let (paths, cfg) = load_or_init_config(&st.vault_root)?;

    let probe = CaptureRequest {
        content: url.clone(),
        source_url: Some(url.clone()),
        ..Default::default()
    };
    let mut capture_type = initial_capture_type(&probe, Some(&url));
    let enriched = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        preview_url(&url, &capture_type),
    )
    .await
    .unwrap_or_default();
    if let Some(t) = enriched.suggested_type.clone() {
        capture_type = t;
    }

    let classification = LocalClassifier::new(cfg.classifier.confidence_threshold).classify_sync(&ClassifyInput {
        content: enriched.body.clone().unwrap_or_else(|| url.clone()),
        intent: String::new(),
        title: enriched.title.clone(),
        source_url: Some(url.clone()),
        capture_type: capture_type.clone(),
        spaces: cfg.spaces.clone(),
    });
    let already_saved_id = BrainIndex::open(&paths.index_db)?
        .find_by_source_url(&url)
        .ok()
        .flatten()
        .filter(|h| h.status != "archived")
        .map(|h| h.id);

    Ok(Json(PreviewResponse {
        domain: enriched.domain.clone().or_else(|| extract_domain(&url)),
        url,
        capture_type,
        title: enriched.title,
        author: enriched.author,
        thumbnail_url: enriched.thumbnail_url,
        duration_secs: enriched.duration_secs,
        summary: enriched.summary,
        already_saved_id,
        suggested_space: classification.space,
    }))
}

#[derive(Deserialize)]
struct AddSpaceReq {
    #[serde(default)]
    slug: Option<String>,
    name: String,
    #[serde(default)]
    description: String,
}

async fn api_add_space(
    State(st): State<DaemonState>,
    Json(req): Json<AddSpaceReq>,
) -> ApiResult<Vec<SpaceCount>> {
    let name = req.name.trim().to_string();
    if name.is_empty() {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "space name is required"));
    }
    let slug = slugify(req.slug.as_deref().filter(|s| !s.trim().is_empty()).unwrap_or(&name));
    if slug.is_empty() {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "space name needs letters or digits"));
    }
    let (paths, mut cfg) = load_or_init_config(&st.vault_root)?;
    if cfg.spaces.iter().any(|s| s.slug == slug) {
        return Err(ApiError::new(StatusCode::CONFLICT, format!("space `{slug}` already exists")));
    }
    cfg.spaces.push(SpaceDef {
        slug,
        name,
        description: req.description.trim().to_string(),
    });
    save_config(&paths, &cfg)?;
    let idx = BrainIndex::open(&paths.index_db)?;
    Ok(Json(idx.space_counts(&cfg.spaces)?))
}

async fn api_delete_space(
    State(st): State<DaemonState>,
    AxPath(slug): AxPath<String>,
) -> ApiResult<Vec<SpaceCount>> {
    if slug == "inbox" {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "the inbox space cannot be deleted"));
    }
    let (paths, mut cfg) = load_or_init_config(&st.vault_root)?;
    let before = cfg.spaces.len();
    cfg.spaces.retain(|s| s.slug != slug);
    let idx = BrainIndex::open(&paths.index_db)?;
    let mut moved = 0usize;
    for item in list_captures(&paths)? {
        if item.frontmatter.space != slug {
            continue;
        }
        update_loaded_capture(&paths, &idx, &item, |current| {
            let in_space = current.frontmatter.space == slug;
            if in_space {
                current.frontmatter.space = "inbox".into();
                moved += 1;
            }
            Ok(in_space)
        })?;
    }
    if before == cfg.spaces.len() && moved == 0 {
        return Err(ApiError::not_found("space"));
    }
    save_config(&paths, &cfg)?;
    idx.reindex_from_vault(&paths)?;
    Ok(Json(idx.space_counts(&cfg.spaces)?))
}

/// Validate an attachment file name: a single path component, no traversal or hidden files.
fn safe_attachment_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && !name.starts_with('.')
        && !name.contains("..")
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}

fn attachment_content_type(name: &str) -> &'static str {
    match name.rsplit('.').next().map(|e| e.to_ascii_lowercase()).as_deref() {
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("gif") => "image/gif",
        Some("pdf") => "application/pdf",
        _ => "application/octet-stream",
    }
}

async fn api_attachment(
    State(st): State<DaemonState>,
    AxPath(filename): AxPath<String>,
) -> Result<Response, ApiError> {
    if !safe_attachment_name(&filename) {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "invalid attachment name"));
    }
    let paths = VaultPaths::from_root(&st.vault_root);
    let path = paths.attachments_dir.join(&filename);
    let bytes = match tokio::fs::read(&path).await {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(ApiError::not_found("attachment"))
        }
        Err(e) => return Err(ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())),
    };
    Ok((
        [
            (header::CONTENT_TYPE, attachment_content_type(&filename)),
            (header::CACHE_CONTROL, "private, max-age=3600"),
        ],
        bytes,
    )
        .into_response())
}

#[derive(Deserialize)]
struct SyncTriggerRequest {
    passphrase: Option<String>,
}

async fn api_sync(
    State(st): State<DaemonState>,
    Json(req): Json<SyncTriggerRequest>,
) -> ApiResult<engram_sync::SyncCycleReport> {
    let (paths, cfg) = load_or_init_config(&st.vault_root)?;
    let salt = cfg
        .sync
        .key_salt_b64
        .as_deref()
        .ok_or_else(|| ApiError::new(StatusCode::BAD_REQUEST, "sync is not configured (run `engram login` first)"))?;
    let key = if let Some(pass) = req.passphrase.filter(|s| !s.is_empty()) {
        let derived = VaultKey::derive_from_passphrase(&pass, salt)
            .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, format!("invalid passphrase: {e}")))?;
        *st.vault_key.lock().await = Some(derived.clone());
        derived
    } else {
        st.vault_key
            .lock()
            .await
            .clone()
            .ok_or_else(|| ApiError::new(StatusCode::UNAUTHORIZED, "enter your vault passphrase to sync"))?
    };
    let engine = SyncEngine::new(paths);
    let rep = engine
        .sync_once(&cfg, &key)
        .await
        .map_err(|e| ApiError::new(StatusCode::BAD_GATEWAY, format!("{e:#}")))?;
    Ok(Json(rep))
}

#[derive(Deserialize)]
struct ReconcileReq {
    #[serde(default)]
    apply: bool,
}

async fn api_reconcile(
    State(st): State<DaemonState>,
    Json(req): Json<ReconcileReq>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    let (paths, cfg) = load_or_init_config(&st.vault_root).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let home = dirs::home_dir().ok_or(StatusCode::INTERNAL_SERVER_ERROR)?;
    let plan = plan_reconcile(&home, &paths, &cfg).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let applied = if req.apply {
        apply_reconcile_plan(&plan).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
    } else {
        0
    };
    Ok(Json(serde_json::json!({ "plan": plan, "applied": applied })))
}

#[derive(Deserialize)]
struct RegisterMcpReq {
    #[serde(default = "default_harness_all")]
    harness: String,
}
fn default_harness_all() -> String {
    "all".into()
}

/// Connect Engram's MCP server to one harness or `all` installed ones.
/// Response: `{ "registered": "<harness|all>", "file": <path of first success>, "results": [...] }`.
async fn api_register_mcp(
    State(st): State<DaemonState>,
    Json(req): Json<RegisterMcpReq>,
) -> ApiResult<serde_json::Value> {
    let (paths, _cfg) = load_or_init_config(&st.vault_root)?;
    let home = dirs::home_dir()
        .ok_or_else(|| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "no home directory"))?;
    let bin = std::env::current_exe()
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
        .to_string_lossy()
        .to_string();
    let all = req.harness.trim().eq_ignore_ascii_case("all");
    let results = connect_harnesses(&home, &req.harness, &bin, &paths.root.to_string_lossy());
    if !all {
        if let Some(err) = results.first().and_then(|r| r.error.clone()) {
            return Err(ApiError::new(StatusCode::BAD_REQUEST, err));
        }
    }
    let registered = if all {
        "all".to_string()
    } else {
        HarnessId::parse(&req.harness).as_str().to_string()
    };
    let file = results.iter().find_map(|r| r.file.clone());
    Ok(Json(serde_json::json!({
        "registered": registered,
        "file": file,
        "results": results
    })))
}

#[derive(Deserialize)]
struct AddMountReq {
    name: String,
    path: String,
    #[serde(default = "default_mount_kind")]
    kind: String,
}
fn default_mount_kind() -> String {
    "skills_repo".into()
}

async fn api_add_mount(
    State(st): State<DaemonState>,
    Json(req): Json<AddMountReq>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    let (paths, mut cfg) = load_or_init_config(&st.vault_root).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    if !cfg.sources.iter().any(|s| s.path == req.path) {
        cfg.sources.push(SourceMountConfig {
            name: req.name,
            path: req.path,
            kind: req.kind,
            enabled: true,
        });
        save_config(&paths, &cfg).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    }
    Ok(Json(serde_json::json!({ "sources": cfg.sources })))
}

// ============================================================================
// Streamable HTTP MCP Endpoint (`POST/GET/DELETE /mcp`)
// ============================================================================

#[derive(Deserialize, Default)]
struct McpQuery {
    token: Option<String>,
}

fn check_mcp_http_auth(
    vault_root: &PathBuf,
    headers: &HeaderMap,
    query: &McpQuery,
) -> Result<String, StatusCode> {
    let (_, cfg) = load_or_init_config(vault_root).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let expected = std::env::var("ENGRAM_MCP_TOKEN")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or(cfg.mcp_http_token);

    if let Some(secret) = expected {
        let header_tok = headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.strip_prefix("Bearer ").or_else(|| s.strip_prefix("bearer ")));
        let provided = header_tok.or(query.token.as_deref());
        if provided != Some(secret.as_str()) {
            return Err(StatusCode::UNAUTHORIZED);
        }
    }

    Ok(cfg.device_id)
}

async fn mcp_http_post(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(query): Query<McpQuery>,
    Json(payload): Json<serde_json::Value>,
) -> Result<Response, StatusCode> {
    let session_id = check_mcp_http_auth(&st.vault_root, &headers, &query)?;
    let server = McpServer::new(st.vault_root.clone());

    match server.handle_value(payload).await {
        Some(reply) => {
            let mut resp = Json(reply).into_response();
            if let Ok(val) = HeaderValue::from_str(&session_id) {
                resp.headers_mut().insert("Mcp-Session-Id", val);
            }
            Ok(resp)
        }
        None => {
            let mut resp = StatusCode::ACCEPTED.into_response();
            if let Ok(val) = HeaderValue::from_str(&session_id) {
                resp.headers_mut().insert("Mcp-Session-Id", val);
            }
            Ok(resp)
        }
    }
}

async fn mcp_http_get(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(query): Query<McpQuery>,
) -> Result<Response, StatusCode> {
    let _session_id = check_mcp_http_auth(&st.vault_root, &headers, &query)?;
    let accepts_sse = headers
        .get("accept")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.contains("text/event-stream"))
        .unwrap_or(false);
    if !accepts_sse {
        return Err(StatusCode::METHOD_NOT_ALLOWED);
    }
    let stream = stream::pending::<Result<Event, Infallible>>();
    Ok(Sse::new(stream).keep_alive(KeepAlive::default()).into_response())
}

async fn mcp_http_delete(
    State(st): State<DaemonState>,
    headers: HeaderMap,
    Query(query): Query<McpQuery>,
) -> Result<StatusCode, StatusCode> {
    let _ = check_mcp_http_auth(&st.vault_root, &headers, &query)?;
    Ok(StatusCode::NO_CONTENT)
}


#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request as HttpRequest;
    use tempfile::TempDir;
    use tower::ServiceExt;

    fn test_app() -> (TempDir, Router, VaultPaths) {
        let tmp = TempDir::new().unwrap();
        let cfg = init_vault(tmp.path(), vec![]).unwrap();
        let paths = VaultPaths::from_root(&cfg.vault_dir);
        let state = DaemonState::new(paths.root.clone(), None);
        (tmp, build_app(state), paths)
    }

    async fn send(app: &Router, method: &str, uri: &str, body: Option<serde_json::Value>) -> (StatusCode, Vec<u8>, Option<String>) {
        let mut req = HttpRequest::builder()
            .method(method)
            .uri(uri)
            .header("host", "127.0.0.1:47821");
        let body = match body {
            Some(v) => {
                req = req.header("content-type", "application/json");
                Body::from(serde_json::to_vec(&v).unwrap())
            }
            None => Body::empty(),
        };
        let resp = app.clone().oneshot(req.body(body).unwrap()).await.unwrap();
        let status = resp.status();
        let ct = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        (status, bytes.to_vec(), ct)
    }

    async fn send_json(app: &Router, method: &str, uri: &str, body: Option<serde_json::Value>) -> (StatusCode, serde_json::Value) {
        let (status, bytes, _) = send(app, method, uri, body).await;
        (status, serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null))
    }

    #[tokio::test]
    async fn capture_crud_pin_search_and_attachments() {
        let (_tmp, app, _paths) = test_app();

        let png_b64 = "iVBORw0KGgo="; // PNG magic bytes
        let (st, item) = send_json(&app, "POST", "/api/capture", Some(serde_json::json!({
            "content": "Onboarding checklist layout",
            "intent": "ui reference for onboarding #design",
            "attachment_base64": png_b64,
            "attachment_ext": "png",
            "skip_enrich": true
        }))).await;
        assert_eq!(st, StatusCode::OK, "{item}");
        let id = item["frontmatter"]["id"].as_str().unwrap().to_string();
        assert_eq!(item["frontmatter"]["type"], "screenshot");
        let att = item["frontmatter"]["attachment_path"].as_str().unwrap().to_string();
        let file_name = att.strip_prefix("attachments/").unwrap();

        let (st, bytes, ct) = send(&app, "GET", &format!("/api/attachments/{file_name}"), None).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(ct.as_deref(), Some("image/png"));
        assert_eq!(&bytes[..4], &[0x89, b'P', b'N', b'G']);
        for bad in ["..%2Fengram.toml", ".hidden", "a%2Fb.png"] {
            let (st, _, _) = send(&app, "GET", &format!("/api/attachments/{bad}"), None).await;
            assert!(st == StatusCode::BAD_REQUEST || st == StatusCode::NOT_FOUND, "{bad} -> {st}");
        }

        let (st, got) = send_json(&app, "GET", &format!("/api/captures/{id}"), None).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(got["frontmatter"]["id"], id.as_str());
        let (st, _) = send_json(&app, "GET", "/api/captures/NOPE", None).await;
        assert_eq!(st, StatusCode::NOT_FOUND);

        let (st, patched) = send_json(&app, "PATCH", &format!("/api/captures/{id}"), Some(serde_json::json!({
            "pinned": true, "title": "Onboarding UI", "space": "building", "tags": ["design", "#Onboarding"],
            "body": "A clean onboarding checklist with progress dots and skip links."
        }))).await;
        assert_eq!(st, StatusCode::OK, "{patched}");
        assert_eq!(patched["frontmatter"]["pinned"], true);
        assert_eq!(patched["frontmatter"]["tags"], serde_json::json!(["design", "onboarding"]));
        assert!(patched["frontmatter"]["word_count"].as_u64().unwrap() >= 9);

        let (_, hits) = send_json(&app, "GET", "/api/search?q=onbording&pinned=true", None).await;
        assert_eq!(hits[0]["id"], id.as_str());
        assert_eq!(hits[0]["pinned"], true);
        let (_, listed) = send_json(&app, "GET", "/api/captures?type=screenshot&space=building&pinned=true", None).await;
        assert_eq!(listed.as_array().unwrap().len(), 1);

        let (_, status) = send_json(&app, "GET", "/api/status", None).await;
        assert_eq!(status["pinned_count"], 1);
        assert_eq!(status["type_counts"]["screenshot"], 1);

        let (st, del) = send_json(&app, "DELETE", &format!("/api/captures/{id}"), None).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(del, serde_json::json!({"deleted": true, "id": id}));
        let (st, _, _) = send(&app, "GET", &format!("/api/attachments/{file_name}"), None).await;
        assert_eq!(st, StatusCode::NOT_FOUND);
        let (_, listed) = send_json(&app, "GET", "/api/captures", None).await;
        assert!(listed.as_array().unwrap().is_empty());
    }

    #[tokio::test]
    async fn spaces_add_and_delete_reassigns_to_inbox() {
        let (_tmp, app, _paths) = test_app();
        let (st, spaces) = send_json(&app, "POST", "/api/spaces", Some(serde_json::json!({"name": "Design Systems", "description": "tokens"}))).await;
        assert_eq!(st, StatusCode::OK);
        assert!(spaces.as_array().unwrap().iter().any(|s| s["slug"] == "design-systems"));
        let (st, _) = send_json(&app, "POST", "/api/spaces", Some(serde_json::json!({"name": "design systems"}))).await;
        assert_eq!(st, StatusCode::CONFLICT);

        let (_, item) = send_json(&app, "POST", "/api/capture", Some(serde_json::json!({
            "content": "Token naming", "intent": "x", "space": "design-systems", "skip_enrich": true
        }))).await;
        let id = item["frontmatter"]["id"].as_str().unwrap().to_string();

        let (st, _) = send_json(&app, "DELETE", "/api/spaces/inbox", None).await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
        let (st, spaces) = send_json(&app, "DELETE", "/api/spaces/design-systems", None).await;
        assert_eq!(st, StatusCode::OK);
        assert!(!spaces.as_array().unwrap().iter().any(|s| s["slug"] == "design-systems"));
        let inbox = spaces.as_array().unwrap().iter().find(|s| s["slug"] == "inbox").unwrap();
        assert_eq!(inbox["count"], 1);
        let (_, got) = send_json(&app, "GET", &format!("/api/captures/{id}"), None).await;
        assert_eq!(got["frontmatter"]["space"], "inbox");
        let (st, _) = send_json(&app, "DELETE", "/api/spaces/nope", None).await;
        assert_eq!(st, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn preview_rejects_non_urls_and_flags_duplicates_offline() {
        let (_tmp, app, _paths) = test_app();
        let (st, _) = send_json(&app, "POST", "/api/preview", Some(serde_json::json!({"url": "not a url"}))).await;
        assert_eq!(st, StatusCode::BAD_REQUEST);

        // Unroutable host: enrichment fails fast but the preview still answers.
        let (_, item) = send_json(&app, "POST", "/api/capture", Some(serde_json::json!({
            "content": "http://127.0.0.1:9/article?utm_source=a", "intent": "read later", "skip_enrich": true
        }))).await;
        let id = item["frontmatter"]["id"].as_str().unwrap().to_string();
        let (st, prev) = send_json(&app, "POST", "/api/preview", Some(serde_json::json!({"url": "http://127.0.0.1:9/article/"}))).await;
        assert_eq!(st, StatusCode::OK, "{prev}");
        assert_eq!(prev["already_saved_id"], id.as_str());
        assert_eq!(prev["capture_type"], "link");
        assert!(prev["suggested_space"].is_string());
    }

    #[test]
    fn watcher_sync_handles_external_add_edit_delete() {
        let tmp = TempDir::new().unwrap();
        let cfg = init_vault(tmp.path(), vec![]).unwrap();
        let paths = VaultPaths::from_root(&cfg.vault_dir);
        let idx = BrainIndex::open(&paths.index_db).unwrap();

        let file = paths.captures_dir.join("01EXTERNAL-note.md");
        std::fs::write(&file, "---\nid: 01EXTERNAL\ntype: note\ntitle: Obsidian note\ncaptured_at: 2025-01-01T00:00:00Z\nspace: inbox\nintent: written in obsidian\n---\n\nfirst draft about kerning").unwrap();
        assert_eq!(sync_capture_path(&paths, &idx, &file).unwrap(), "upserted");
        assert_eq!(idx.search("kerning", None, None, 5).unwrap().len(), 1);

        std::fs::write(&file, "---\nid: 01EXTERNAL\ntype: note\ntitle: Obsidian note\ncaptured_at: 2025-01-01T00:00:00Z\nspace: inbox\nintent: written in obsidian\npinned: true\n---\n\nsecond draft about ligatures").unwrap();
        sync_capture_path(&paths, &idx, &file).unwrap();
        assert!(idx.search("kerning", None, None, 5).unwrap().is_empty());
        assert!(idx.search("ligatures", None, None, 5).unwrap()[0].pinned);

        std::fs::remove_file(&file).unwrap();
        assert_eq!(sync_capture_path(&paths, &idx, &file).unwrap(), "removed");
        assert_eq!(idx.count().unwrap(), 0);

        let other = paths.root.join("engram.toml");
        assert_eq!(sync_capture_path(&paths, &idx, &other).unwrap(), "ignored");
    }

    #[test]
    fn connect_all_only_touches_installed_apps() {
        let home = TempDir::new().unwrap();
        std::fs::create_dir_all(home.path().join("Library/Application Support/Claude")).unwrap();
        let results = connect_harnesses(home.path(), "all", "/bin/engram", "/vault");
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].harness, HarnessId::ClaudeDesktop);
        assert!(home.path().join("Library/Application Support/Claude/claude_desktop_config.json").exists());

        let one = connect_harnesses(home.path(), "cursor", "/bin/engram", "/vault");
        assert!(one[0].error.is_none());
        assert!(home.path().join(".cursor/mcp.json").exists());
        assert!(safe_attachment_name("01ABC.png"));
        assert!(!safe_attachment_name("../x.png"));
        assert!(!safe_attachment_name("a/b.png"));
    }
}
