//! Local SQLite Focus ledger, atomic intervention budget reservation, and async Stage-1
//! Decision Model evaluator.
//!
//! All data stays inside `<vault>/.thatthing/focus/activity.sqlite` (directory `0700`, files `0600`,
//! rolling 14-day TTL) and is never uploaded by E2EE vault sync.

use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::json;
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use thatthing_core::{
    DirectiveSpec, TurnDecision, TurnEvalInput, VaultPaths, append_synced_focus_event,
    build_directive, ensure_focus_dir, evaluate_turn, focus_db_path, load_config,
    load_focus_config, local_day_key_at, repo_matches_any, synced_focus_events_dir,
};
use thatthing_index::{GenericDecisionQuestion, GenericDecisionsClient, GenericQuestionKind};
use thatthing_protocol::{
    CommitmentStateKind, CommitmentStatus, FocusActor, FocusConfig, FocusDecisionEvalDiagnostic,
    FocusDelivery, FocusDiagnosticsResponse, FocusFeedbackVerdict, FocusInterventionDiagnostic,
    FocusLogRequest, FocusPass, FocusPassRequest, FocusPassScope, FocusSyncEvent,
    FocusTurnDiagnostic, FocusTurnRequest, FocusTurnResponse,
};
use tracing::debug;
use uuid::Uuid;

const RETENTION_MS: i64 = 14 * 24 * 60 * 60 * 1000;
const RECENT_WINDOW_TURNS: usize = 8;

#[derive(Clone)]
pub(crate) struct FocusStore {
    paths: VaultPaths,
    conn: Arc<Mutex<Connection>>,
}

impl FocusStore {
    pub(crate) fn open(paths: VaultPaths) -> Result<Self> {
        ensure_focus_dir(&paths)?;
        let db_path = focus_db_path(&paths);
        let conn = Connection::open(&db_path)
            .with_context(|| format!("failed to open focus db {}", db_path.display()))?;
        conn.busy_timeout(std::time::Duration::from_millis(500))?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA foreign_keys = ON;
             CREATE TABLE IF NOT EXISTS turns (
                 event_id TEXT PRIMARY KEY,
                 day_key TEXT NOT NULL,
                 device_name TEXT,
                 harness TEXT NOT NULL,
                 session_id TEXT NOT NULL,
                 root_session_id TEXT,
                 turn_id TEXT,
                 actor TEXT NOT NULL,
                 canonical_repo_id TEXT,
                 cwd TEXT,
                 model TEXT,
                 snippet TEXT,
                 decision TEXT NOT NULL,
                 observed_at_ms INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS sync_cursors (
                 filename TEXT PRIMARY KEY,
                 byte_offset INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_turns_day_repo_actor
                 ON turns(day_key, canonical_repo_id, actor, observed_at_ms);
             CREATE INDEX IF NOT EXISTS idx_turns_observed
                 ON turns(observed_at_ms);

             CREATE TABLE IF NOT EXISTS commitment_events (
                 event_id TEXT PRIMARY KEY,
                 day_key TEXT NOT NULL,
                 commitment_id TEXT NOT NULL,
                 action TEXT NOT NULL,
                 delta INTEGER NOT NULL DEFAULT 0,
                 source TEXT NOT NULL,
                 note TEXT,
                 created_at_ms INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_commitment_events_day
                 ON commitment_events(day_key, commitment_id, created_at_ms);

             CREATE TABLE IF NOT EXISTS passes (
                 id TEXT PRIMARY KEY,
                 scope TEXT NOT NULL,
                 target TEXT,
                 reason TEXT,
                 created_at_ms INTEGER NOT NULL,
                 expires_at_ms INTEGER NOT NULL,
                 revoked_at_ms INTEGER
             );

             CREATE TABLE IF NOT EXISTS interventions (
                 id TEXT PRIMARY KEY,
                 day_key TEXT NOT NULL,
                 harness TEXT NOT NULL,
                 session_id TEXT NOT NULL,
                 canonical_repo_id TEXT,
                 loop_label TEXT,
                 delivery TEXT NOT NULL,
                 status TEXT NOT NULL,
                 reason TEXT NOT NULL,
                 created_at_ms INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_interventions_day
                 ON interventions(day_key, created_at_ms);

             CREATE TABLE IF NOT EXISTS decision_evals (
                 id TEXT PRIMARY KEY,
                 day_key TEXT NOT NULL,
                 session_id TEXT NOT NULL,
                 canonical_repo_id TEXT,
                 provider TEXT NOT NULL,
                 activity_intent TEXT,
                 p_advancing REAL,
                 p_refuge REAL,
                 p_stalling REAL,
                 p_exception REAL,
                 nudge_score REAL,
                 nudge_confidence REAL,
                 would_nudge INTEGER NOT NULL DEFAULT 0,
                 consumed INTEGER NOT NULL DEFAULT 0,
                 reason TEXT,
                 raw_json TEXT,
                 created_at_ms INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_decision_evals_day
                 ON decision_evals(day_key, created_at_ms);",
        )?;
        // Migrate pre-sync local DBs cleanly if `device_name` column is absent.
        let _ = conn.execute("ALTER TABLE turns ADD COLUMN device_name TEXT", []);
        enforce_private_db_perms(&db_path);
        let store = Self {
            paths,
            conn: Arc::new(Mutex::new(conn)),
        };
        let _ = store.ingest_synced_events();
        Ok(store)
    }

    fn device_identity(&self) -> (String, String) {
        load_config(&self.paths)
            .map(|c| (c.device_id, c.device_name))
            .unwrap_or_else(|_| ("local".into(), "macOS".into()))
    }

    fn emit_sync_event(&self, cfg: &FocusConfig, ts_ms: i64, event: &FocusSyncEvent) {
        if !cfg.sync_enabled {
            return;
        }
        let (device_id, _) = self.device_identity();
        if let Err(e) = append_synced_focus_event(&self.paths, &device_id, ts_ms, event) {
            debug!("failed to append synced focus event: {e:#}");
        }
    }

    /// Incrementally replays any new lines from `<vault>/focus/events/*.jsonl` into local SQLite.
    /// Safe to call repeatedly after sync pulls, file watcher events, or daemon startup.
    pub(crate) fn ingest_synced_events(&self) -> Result<usize> {
        let dir = synced_focus_events_dir(&self.paths);
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return Ok(0);
        };
        let mut files: Vec<(String, PathBuf)> = entries
            .flatten()
            .filter_map(|e| {
                let path = e.path();
                let is_jsonl = path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("jsonl"));
                if !is_jsonl || !path.is_file() {
                    return None;
                }
                let name = path.file_name()?.to_string_lossy().to_string();
                Some((name, path))
            })
            .collect();
        files.sort_by(|a, b| a.0.cmp(&b.0));

        let mut applied = 0usize;
        let mut conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        for (name, path) in files {
            let Ok(meta) = std::fs::metadata(&path) else {
                continue;
            };
            let file_len = meta.len();
            let saved_offset: u64 = tx
                .query_row(
                    "SELECT byte_offset FROM sync_cursors WHERE filename = ?1",
                    params![name],
                    |r| r.get::<_, i64>(0),
                )
                .optional()?
                .map(|v| v.max(0) as u64)
                .unwrap_or(0);
            if file_len == saved_offset {
                continue;
            }
            let start_offset = if file_len < saved_offset {
                0
            } else {
                saved_offset
            };
            let Ok(mut file) = std::fs::File::open(&path) else {
                continue;
            };
            if file.seek(SeekFrom::Start(start_offset)).is_err() {
                continue;
            }
            let mut reader = BufReader::new(file);
            let mut cursor = start_offset;
            let mut line = String::new();
            loop {
                line.clear();
                let n = match reader.read_line(&mut line) {
                    Ok(n) => n,
                    Err(_) => break,
                };
                if n == 0 {
                    break;
                }
                if !line.ends_with('\n') {
                    break;
                }
                cursor += n as u64;
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if let Ok(ev) = serde_json::from_str::<FocusSyncEvent>(trimmed)
                    && apply_sync_event_tx(&tx, &ev)?
                {
                    applied += 1;
                }
            }
            tx.execute(
                "INSERT INTO sync_cursors (filename, byte_offset) VALUES (?1, ?2)
                 ON CONFLICT(filename) DO UPDATE SET byte_offset = excluded.byte_offset",
                params![name, cursor as i64],
            )?;
        }
        tx.commit()?;
        Ok(applied)
    }

    /// Exports today's local focus records into this device's append-only sync file when enabling
    /// cross-device focus sync.
    pub(crate) fn export_today_to_sync_log(&self, cfg: &FocusConfig, now_ms: i64) -> Result<usize> {
        let day_key = local_day_key_at(now_ms, cfg.day_reset_hour);
        let (device_id, device_name) = self.device_identity();
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let mut events = Vec::new();

        {
            let mut stmt = conn.prepare(
                "SELECT event_id, harness, session_id, actor, canonical_repo_id, decision, observed_at_ms
                 FROM turns WHERE day_key = ?1 ORDER BY observed_at_ms ASC",
            )?;
            let rows = stmt
                .query_map(params![day_key], |r| {
                    Ok(FocusSyncEvent::Turn {
                        event_id: r.get(0)?,
                        device_id: device_id.clone(),
                        device_name: device_name.clone(),
                        day_key: day_key.clone(),
                        harness: r.get(1)?,
                        session_id: r.get(2)?,
                        actor: FocusActor::parse(&r.get::<_, String>(3)?),
                        canonical_repo_id: r.get(4)?,
                        decision: r.get(5)?,
                        observed_at_ms: r.get(6)?,
                    })
                })?
                .flatten();
            events.extend(rows);
        }
        {
            let mut stmt = conn.prepare(
                "SELECT event_id, commitment_id, action, delta, source, note, created_at_ms
                 FROM commitment_events WHERE day_key = ?1 ORDER BY created_at_ms ASC",
            )?;
            let rows = stmt
                .query_map(params![day_key], |r| {
                    Ok(FocusSyncEvent::Commitment {
                        event_id: r.get(0)?,
                        device_id: device_id.clone(),
                        day_key: day_key.clone(),
                        commitment_id: r.get(1)?,
                        action: r.get(2)?,
                        delta: r.get(3)?,
                        source: r.get(4)?,
                        note: r.get(5)?,
                        created_at_ms: r.get(6)?,
                    })
                })?
                .flatten();
            events.extend(rows);
        }
        {
            let mut stmt = conn.prepare(
                "SELECT id, scope, target, reason, created_at_ms, expires_at_ms
                 FROM passes WHERE revoked_at_ms IS NULL AND expires_at_ms > ?1",
            )?;
            let rows = stmt
                .query_map(params![now_ms], |r| {
                    let scope_raw: String = r.get(1)?;
                    Ok(FocusSyncEvent::Pass {
                        id: r.get(0)?,
                        device_id: device_id.clone(),
                        scope: FocusPassScope::parse(&scope_raw).unwrap_or(FocusPassScope::Day),
                        target: r.get(2)?,
                        reason: r.get(3)?,
                        created_at_ms: r.get(4)?,
                        expires_at_ms: r.get(5)?,
                    })
                })?
                .flatten();
            events.extend(rows);
        }
        {
            let mut stmt = conn.prepare(
                "SELECT id, harness, session_id, canonical_repo_id, loop_label, delivery, status, reason, created_at_ms
                 FROM interventions WHERE day_key = ?1 ORDER BY created_at_ms ASC",
            )?;
            let rows = stmt
                .query_map(params![day_key], |r| {
                    let del_raw: String = r.get(5)?;
                    Ok(FocusSyncEvent::Intervention {
                        id: r.get(0)?,
                        device_id: device_id.clone(),
                        day_key: day_key.clone(),
                        harness: r.get(1)?,
                        session_id: r.get(2)?,
                        canonical_repo_id: r.get(3)?,
                        loop_label: r.get(4)?,
                        delivery: FocusDelivery::parse(&del_raw).unwrap_or(FocusDelivery::Model),
                        status: r.get(6)?,
                        reason: r.get(7)?,
                        created_at_ms: r.get(8)?,
                    })
                })?
                .flatten();
            events.extend(rows);
        }
        drop(conn);

        for ev in &events {
            let ts = match ev {
                FocusSyncEvent::Turn { observed_at_ms, .. } => *observed_at_ms,
                FocusSyncEvent::Commitment { created_at_ms, .. }
                | FocusSyncEvent::Pass { created_at_ms, .. }
                | FocusSyncEvent::Intervention { created_at_ms, .. }
                | FocusSyncEvent::Feedback { created_at_ms, .. } => *created_at_ms,
                FocusSyncEvent::PassRevoke { revoked_at_ms, .. } => *revoked_at_ms,
            };
            let _ = append_synced_focus_event(&self.paths, &device_id, ts, ev);
        }
        Ok(events.len())
    }

    pub(crate) fn now_ms() -> i64 {
        chrono::Utc::now().timestamp_millis()
    }

    /// Ingests a hook turn event, evaluates Stage-0 deterministic rules (plus any cached Stage-1
    /// Decision Model verdict when `shadow_only == false`), and transactionally reserves the
    /// daily intervention budget via `BEGIN IMMEDIATE`.
    pub(crate) fn record_turn(
        &self,
        cfg: &FocusConfig,
        req: &FocusTurnRequest,
    ) -> Result<(FocusTurnResponse, bool)> {
        let day_key = local_day_key_at(req.observed_at_ms, cfg.day_reset_hour);
        let stored_snippet = if cfg.decisions.metadata_only {
            None
        } else {
            req.snippet.clone()
        };

        let mut conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        // Deduplicate by stable source event_id.
        let existing: Option<String> = tx
            .query_row(
                "SELECT decision FROM turns WHERE event_id = ?1",
                params![req.event_id],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(prev_decision) = existing {
            return Ok((
                FocusTurnResponse {
                    accepted: true,
                    duplicate: true,
                    actor: req.actor,
                    decision: prev_decision,
                    directive: None,
                },
                false,
            ));
        }

        let (device_id, local_device_name) = self.device_identity();
        let device_name = req
            .device_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or(local_device_name);
        // Insert turn first so repo count / first timestamp include this turn cleanly.
        tx.execute(
            "INSERT INTO turns (
                event_id, day_key, device_name, harness, session_id, root_session_id, turn_id,
                actor, canonical_repo_id, cwd, model, snippet, decision, observed_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            params![
                req.event_id,
                day_key,
                device_name,
                req.harness,
                req.session_id,
                req.root_session_id,
                req.turn_id,
                req.actor.as_str(),
                req.canonical_repo_id,
                req.cwd,
                req.model,
                stored_snippet,
                "pending",
                req.observed_at_ms,
            ],
        )?;

        let commitments = load_commitments_tx(&tx, cfg, &day_key)?;
        let active_passes = load_active_passes_tx(&tx, req.observed_at_ms)?;

        let (repo_human_turn_count, repo_first_human_turn_ms) =
            if let Some(repo) = req.canonical_repo_id.as_deref() {
                tx.query_row(
                    "SELECT COUNT(*), MIN(observed_at_ms)
                     FROM turns
                     WHERE day_key = ?1 AND canonical_repo_id = ?2 AND actor = 'human'",
                    params![day_key, repo],
                    |r| Ok((r.get::<_, u32>(0)?, r.get::<_, Option<i64>>(1)?)),
                )?
            } else {
                (0, None)
            };

        let interventions_today: u32 = tx.query_row(
            "SELECT COUNT(*) FROM interventions
             WHERE day_key = ?1 AND status != 'cancelled'",
            params![day_key],
            |r| r.get(0),
        )?;

        let session_already_nudged: bool = tx.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM interventions
                WHERE day_key = ?1 AND session_id = ?2 AND status != 'cancelled'
            )",
            params![day_key, req.session_id],
            |r| r.get(0),
        )?;

        // Check for an unconsumed high-confidence Stage-1 Decision Model verdict for today.
        let cached_eval: Option<(String, String, Option<String>)> = tx
            .query_row(
                "SELECT id, COALESCE(reason, 'decision model detected drift'), activity_intent
                 FROM decision_evals
                 WHERE day_key = ?1 AND would_nudge = 1 AND consumed = 0
                 ORDER BY created_at_ms DESC LIMIT 1",
                params![day_key],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let cached_ref = cached_eval
            .as_ref()
            .map(|(_, reason, intent)| (reason.as_str(), intent.as_deref()));

        let eval = evaluate_turn(&TurnEvalInput {
            config: cfg,
            actor: req.actor,
            session_id: &req.session_id,
            canonical_repo_id: req.canonical_repo_id.as_deref(),
            observed_at_ms: req.observed_at_ms,
            commitments: &commitments,
            active_passes: &active_passes,
            repo_human_turn_count,
            repo_first_human_turn_ms,
            interventions_today,
            session_already_nudged,
            cached_decision_reason: cached_ref,
        });

        let mut sync_intervention: Option<FocusSyncEvent> = None;
        let (decision_str, directive, should_eval_async) = match eval {
            TurnDecision::Silent { code } => {
                let eligible_async = req.actor == FocusActor::Human
                    && cfg.decisions.enabled
                    && !matches!(
                        code,
                        "mode_paused" | "active_pass" | "exempt_repo" | "all_commitments_completed"
                    );
                (code.to_string(), None, eligible_async)
            }
            TurnDecision::ShadowWouldIntervene {
                code,
                reason,
                loop_label,
            } => {
                let id = Uuid::new_v4().to_string();
                tx.execute(
                    "INSERT INTO interventions (
                        id, day_key, harness, session_id, canonical_repo_id,
                        loop_label, delivery, status, reason, created_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'shadow', ?8, ?9)",
                    params![
                        id,
                        day_key,
                        req.harness,
                        req.session_id,
                        req.canonical_repo_id,
                        loop_label,
                        cfg.delivery.as_str(),
                        reason,
                        req.observed_at_ms,
                    ],
                )?;
                sync_intervention = Some(FocusSyncEvent::Intervention {
                    id,
                    device_id: device_id.clone(),
                    day_key: day_key.clone(),
                    harness: req.harness.clone(),
                    session_id: req.session_id.clone(),
                    canonical_repo_id: req.canonical_repo_id.clone(),
                    loop_label,
                    delivery: cfg.delivery,
                    status: "shadow".into(),
                    reason,
                    created_at_ms: req.observed_at_ms,
                });
                (
                    format!("shadow:{code}"),
                    None,
                    req.actor == FocusActor::Human && cfg.decisions.enabled,
                )
            }
            TurnDecision::Intervene {
                code,
                reason,
                loop_label,
                commitment_state,
                phrase,
                ..
            } => {
                let id = Uuid::new_v4().to_string();
                tx.execute(
                    "INSERT INTO interventions (
                        id, day_key, harness, session_id, canonical_repo_id,
                        loop_label, delivery, status, reason, created_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'delivered', ?8, ?9)",
                    params![
                        id,
                        day_key,
                        req.harness,
                        req.session_id,
                        req.canonical_repo_id,
                        loop_label,
                        cfg.delivery.as_str(),
                        reason,
                        req.observed_at_ms,
                    ],
                )?;
                sync_intervention = Some(FocusSyncEvent::Intervention {
                    id: id.clone(),
                    device_id: device_id.clone(),
                    day_key: day_key.clone(),
                    harness: req.harness.clone(),
                    session_id: req.session_id.clone(),
                    canonical_repo_id: req.canonical_repo_id.clone(),
                    loop_label: loop_label.clone(),
                    delivery: cfg.delivery,
                    status: "delivered".into(),
                    reason: reason.clone(),
                    created_at_ms: req.observed_at_ms,
                });
                if code == "decision_model_verdict"
                    && let Some((eval_id, _, _)) = &cached_eval
                {
                    tx.execute(
                        "UPDATE decision_evals SET consumed = 1 WHERE id = ?1",
                        params![eval_id],
                    )?;
                }
                let dir = build_directive(DirectiveSpec {
                    intervention_id: id,
                    delivery: cfg.delivery,
                    repo: req.canonical_repo_id.as_deref(),
                    phrase: &phrase,
                    commitment_state,
                    boundaries: &cfg.boundaries,
                    reason,
                    loop_label,
                });
                (format!("intervene:{code}"), Some(dir), false)
            }
        };

        tx.execute(
            "UPDATE turns SET decision = ?1 WHERE event_id = ?2",
            params![decision_str, req.event_id],
        )?;

        // Periodic rolling retention prune (14 days).
        let cutoff = req.observed_at_ms - RETENTION_MS;
        let _ = tx.execute(
            "DELETE FROM turns WHERE observed_at_ms < ?1",
            params![cutoff],
        );
        let _ = tx.execute(
            "DELETE FROM decision_evals WHERE created_at_ms < ?1",
            params![cutoff],
        );

        tx.commit()?;
        drop(conn);
        enforce_private_db_perms(&focus_db_path(&self.paths));

        if cfg.sync_enabled {
            let turn_ev = FocusSyncEvent::Turn {
                event_id: req.event_id.clone(),
                device_id,
                device_name,
                day_key,
                harness: req.harness.clone(),
                session_id: req.session_id.clone(),
                actor: req.actor,
                canonical_repo_id: req.canonical_repo_id.clone(),
                decision: decision_str.clone(),
                observed_at_ms: req.observed_at_ms,
            };
            self.emit_sync_event(cfg, req.observed_at_ms, &turn_ev);
            if let Some(int_ev) = sync_intervention {
                self.emit_sync_event(cfg, req.observed_at_ms, &int_ev);
            }
        }

        Ok((
            FocusTurnResponse {
                accepted: true,
                duplicate: false,
                actor: req.actor,
                decision: decision_str,
                directive,
            },
            should_eval_async,
        ))
    }

    pub(crate) fn log_commitment(
        &self,
        cfg: &FocusConfig,
        req: &FocusLogRequest,
        now_ms: i64,
    ) -> Result<Vec<CommitmentStatus>> {
        let day_key = local_day_key_at(now_ms, cfg.day_reset_hour);
        let commitment_id = req
            .commitment_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| cfg.commitments.first().map(|c| c.id.clone()))
            .unwrap_or_else(|| "primary".into());
        let action = req.action.trim().to_ascii_lowercase();
        let delta = match action.as_str() {
            "done" | "complete" | "increment" => req.delta.unwrap_or(1).max(1),
            "pending" | "confirmed_zero" | "reset" => 0,
            other => anyhow::bail!(
                "unsupported focus log action `{other}` (use done, pending, or reset)"
            ),
        };
        let normalized_action = match action.as_str() {
            "done" | "complete" | "increment" => "done",
            "pending" | "confirmed_zero" => "pending",
            _ => "reset",
        };
        let event_id = req
            .event_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| Uuid::new_v4().to_string());
        let source = req
            .source
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("manual");

        let mut conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let inserted = tx.execute(
            "INSERT OR IGNORE INTO commitment_events (
                event_id, day_key, commitment_id, action, delta, source, note, created_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                event_id,
                day_key,
                commitment_id,
                normalized_action,
                delta,
                source,
                req.note,
                now_ms
            ],
        )?;
        let out = load_commitments_tx(&tx, cfg, &day_key)?;
        tx.commit()?;
        drop(conn);
        if inserted > 0 && cfg.sync_enabled {
            let (device_id, _) = self.device_identity();
            self.emit_sync_event(
                cfg,
                now_ms,
                &FocusSyncEvent::Commitment {
                    event_id,
                    device_id,
                    day_key,
                    commitment_id,
                    action: normalized_action.into(),
                    delta,
                    source: source.into(),
                    note: req.note.clone(),
                    created_at_ms: now_ms,
                },
            );
        }
        Ok(out)
    }

    pub(crate) fn create_pass(
        &self,
        cfg: &FocusConfig,
        req: &FocusPassRequest,
        now_ms: i64,
    ) -> Result<FocusPass> {
        let mins = req.duration_minutes.unwrap_or(120).clamp(5, 24 * 60);
        let id = Uuid::new_v4().to_string();
        let expires_at_ms = now_ms + i64::from(mins) * 60_000;
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        conn.execute(
            "INSERT INTO passes (id, scope, target, reason, created_at_ms, expires_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                id,
                req.scope.as_str(),
                req.target,
                req.reason,
                now_ms,
                expires_at_ms
            ],
        )?;
        drop(conn);
        let pass = FocusPass {
            id: id.clone(),
            scope: req.scope,
            target: req.target.clone(),
            reason: req.reason.clone(),
            created_at_ms: now_ms,
            expires_at_ms,
        };
        if cfg.sync_enabled {
            let (device_id, _) = self.device_identity();
            self.emit_sync_event(
                cfg,
                now_ms,
                &FocusSyncEvent::Pass {
                    id,
                    device_id,
                    scope: req.scope,
                    target: req.target.clone(),
                    reason: req.reason.clone(),
                    created_at_ms: now_ms,
                    expires_at_ms,
                },
            );
        }
        Ok(pass)
    }

    pub(crate) fn revoke_pass(&self, cfg: &FocusConfig, id: &str, now_ms: i64) -> Result<bool> {
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let n = conn.execute(
            "UPDATE passes SET revoked_at_ms = ?1 WHERE id = ?2 AND revoked_at_ms IS NULL",
            params![now_ms, id],
        )?;
        drop(conn);
        if n > 0 && cfg.sync_enabled {
            let (device_id, _) = self.device_identity();
            self.emit_sync_event(
                cfg,
                now_ms,
                &FocusSyncEvent::PassRevoke {
                    id: id.to_string(),
                    device_id,
                    revoked_at_ms: now_ms,
                },
            );
        }
        Ok(n > 0)
    }

    pub(crate) fn record_feedback(
        &self,
        cfg: &FocusConfig,
        intervention_id: &str,
        verdict: FocusFeedbackVerdict,
    ) -> Result<bool> {
        let status = format!("feedback_{}", verdict.as_str());
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let n = conn.execute(
            "UPDATE interventions SET status = ?1 WHERE id = ?2",
            params![status, intervention_id],
        )?;
        drop(conn);
        if n > 0 && cfg.sync_enabled {
            let now_ms = Self::now_ms();
            let (device_id, _) = self.device_identity();
            self.emit_sync_event(
                cfg,
                now_ms,
                &FocusSyncEvent::Feedback {
                    intervention_id: intervention_id.to_string(),
                    device_id,
                    verdict,
                    created_at_ms: now_ms,
                },
            );
        }
        Ok(n > 0)
    }

    pub(crate) fn status_snapshot(
        &self,
        cfg: &FocusConfig,
        now_ms: i64,
    ) -> Result<(String, Vec<CommitmentStatus>, Vec<FocusPass>, u32)> {
        let day_key = local_day_key_at(now_ms, cfg.day_reset_hour);
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let commitments = load_commitments_conn(&conn, cfg, &day_key)?;
        let passes = load_active_passes_conn(&conn, now_ms)?;
        let interventions_today: u32 = conn.query_row(
            "SELECT COUNT(*) FROM interventions
             WHERE day_key = ?1 AND status NOT IN ('cancelled', 'shadow')",
            params![day_key],
            |r| r.get(0),
        )?;
        Ok((day_key, commitments, passes, interventions_today))
    }

    pub(crate) fn diagnostics(
        &self,
        cfg: &FocusConfig,
        now_ms: i64,
        limit: usize,
    ) -> Result<FocusDiagnosticsResponse> {
        let limit = limit.clamp(1, 200) as i64;
        let day_key = local_day_key_at(now_ms, cfg.day_reset_hour);
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());

        let mut stmt = conn.prepare(
            "SELECT event_id, device_name, harness, session_id, actor, canonical_repo_id, decision, observed_at_ms
             FROM turns ORDER BY observed_at_ms DESC LIMIT ?1",
        )?;
        let recent_turns = stmt
            .query_map(params![limit], |r| {
                Ok(FocusTurnDiagnostic {
                    event_id: r.get(0)?,
                    device_name: r.get(1)?,
                    harness: r.get(2)?,
                    session_id: r.get(3)?,
                    actor: FocusActor::parse(&r.get::<_, String>(4)?),
                    canonical_repo_id: r.get(5)?,
                    decision: r.get(6)?,
                    observed_at_ms: r.get(7)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        let mut stmt = conn.prepare(
            "SELECT id, day_key, harness, session_id, canonical_repo_id, loop_label, delivery, status, reason, created_at_ms
             FROM interventions ORDER BY created_at_ms DESC LIMIT ?1",
        )?;
        let recent_interventions = stmt
            .query_map(params![limit], |r| {
                let del_raw: String = r.get(6)?;
                Ok(FocusInterventionDiagnostic {
                    id: r.get(0)?,
                    day_key: r.get(1)?,
                    harness: r.get(2)?,
                    session_id: r.get(3)?,
                    canonical_repo_id: r.get(4)?,
                    loop_label: r.get(5)?,
                    delivery: FocusDelivery::parse(&del_raw).unwrap_or(FocusDelivery::Model),
                    status: r.get(7)?,
                    reason: r.get(8)?,
                    created_at_ms: r.get(9)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        let mut stmt = conn.prepare(
            "SELECT id, day_key, session_id, canonical_repo_id, provider, activity_intent,
                    p_advancing, p_refuge, p_stalling, p_exception, nudge_score, nudge_confidence,
                    would_nudge, created_at_ms
             FROM decision_evals ORDER BY created_at_ms DESC LIMIT ?1",
        )?;
        let recent_decision_evals = stmt
            .query_map(params![limit], |r| {
                Ok(FocusDecisionEvalDiagnostic {
                    id: r.get(0)?,
                    day_key: r.get(1)?,
                    session_id: r.get(2)?,
                    canonical_repo_id: r.get(3)?,
                    provider: r.get(4)?,
                    activity_intent: r.get(5)?,
                    p_advancing: r.get(6)?,
                    p_refuge: r.get(7)?,
                    p_stalling: r.get(8)?,
                    p_exception: r.get(9)?,
                    nudge_score: r.get(10)?,
                    nudge_confidence: r.get(11)?,
                    would_nudge: r.get::<_, i64>(12)? != 0,
                    created_at_ms: r.get(13)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        Ok(FocusDiagnosticsResponse {
            day_key,
            mode: cfg.mode,
            recent_turns,
            recent_interventions,
            recent_decision_evals,
        })
    }

    /// Runs an out-of-band Stage-1 Decision Model evaluation (Jev / Gemini Decision 2 / OpenAI
    /// `gpt-6-luna`) on recent confirmed human turns and records calibrated probabilities.
    pub(crate) async fn run_async_decision_eval(
        &self,
        client: GenericDecisionsClient,
        session_id: String,
        canonical_repo_id: Option<String>,
        observed_at_ms: i64,
    ) {
        let Ok((cfg, _)) = load_focus_config(&self.paths) else {
            return;
        };
        if !cfg.decisions.enabled {
            return;
        }
        let day_key = local_day_key_at(observed_at_ms, cfg.day_reset_hour);
        let (commitments, recent_turns) = {
            let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
            let Ok(commitments) = load_commitments_conn(&conn, &cfg, &day_key) else {
                return;
            };
            let mut stmt = match conn.prepare(
                "SELECT harness, model, canonical_repo_id, snippet, observed_at_ms
                 FROM turns
                 WHERE day_key = ?1 AND actor = 'human'
                 ORDER BY observed_at_ms DESC LIMIT ?2",
            ) {
                Ok(s) => s,
                Err(_) => return,
            };
            let rows = stmt
                .query_map(params![day_key, RECENT_WINDOW_TURNS as i64], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, Option<String>>(3)?,
                        r.get::<_, i64>(4)?,
                    ))
                })
                .ok()
                .map(|iter| iter.flatten().collect::<Vec<_>>())
                .unwrap_or_default();
            (commitments, rows)
        };

        if recent_turns.is_empty() {
            return;
        }

        let Some(primary) = commitments.first() else {
            return;
        };
        let mut lines = vec![
            format!(
                "Daily commitment: {} (status: {}, count: {}/{})",
                primary.label,
                primary.state.as_str(),
                primary.count,
                primary.daily_target
            ),
            "Recent confirmed human AI turns (oldest -> newest):".to_string(),
        ];
        let mut turn_json = Vec::new();
        for (harness, model, repo, snippet, ts) in recent_turns.into_iter().rev() {
            let mins_ago = ((observed_at_ms - ts).max(0)) / 60_000;
            let repo_name = repo.as_deref().unwrap_or("unknown");
            let tag = if repo_matches_any(repo_name, &cfg.projects.exempt_repos) {
                "exempt"
            } else if repo_matches_any(repo_name, &cfg.projects.restricted_repos) {
                "restricted"
            } else {
                "neutral"
            };
            let snip = if cfg.decisions.metadata_only {
                None
            } else {
                snippet
            };
            if let Some(s) = snip.as_deref() {
                lines.push(format!(
                    "- {mins_ago}m ago | harness={harness} | repo={repo_name} ({tag}): {s}"
                ));
            } else {
                lines.push(format!(
                    "- {mins_ago}m ago | harness={harness} | repo={repo_name} ({tag})"
                ));
            }
            turn_json.push(json!({
                "mins_ago": mins_ago,
                "harness": harness,
                "model": model,
                "repo": repo_name,
                "tag": tag,
                "snippet": snip,
            }));
        }
        let input_text = lines.join("\n");
        let state_json = json!({
            "commitment": {
                "label": primary.label,
                "status": primary.state.as_str(),
                "count": primary.count,
                "daily_target": primary.daily_target,
            },
            "turns": turn_json,
        });

        let questions = focus_decision_questions();
        let answers = match client.evaluate(&input_text, &state_json, &questions).await {
            Ok(a) => a,
            Err(e) => {
                debug!("async focus decision eval failed: {e:#}");
                return;
            }
        };

        let activity_intent = answers
            .choices
            .get("activity_intent")
            .map(|(v, _)| v.clone());
        let p_advancing = answers.nouls.get("is_advancing_commitment").copied();
        let p_refuge = answers.nouls.get("is_competence_refuge").copied();
        let p_stalling = answers.nouls.get("is_multi_model_stalling").copied();
        let p_exception = answers.nouls.get("is_legitimate_exception").copied();
        let (nudge_score, nudge_confidence) = answers
            .scores
            .get("nudge_appropriateness")
            .copied()
            .map(|(s, c)| (Some(s), c))
            .unwrap_or((None, None));

        // Strict calibrated false-positive gate.
        let would_nudge = p_advancing.unwrap_or(0.0) < 0.30
            && p_exception.unwrap_or(0.0) < 0.25
            && (p_refuge.unwrap_or(0.0) >= 0.82 || p_stalling.unwrap_or(0.0) >= 0.85)
            && nudge_score.unwrap_or(0.0) >= 4.0
            && nudge_confidence.is_none_or(|c| c >= 0.75);

        let reason = format!(
            "decision model ({}) classified `{}` (refuge={:.2}, stalling={:.2}, exception={:.2}, score={:.1})",
            answers.provider,
            activity_intent.as_deref().unwrap_or("unknown"),
            p_refuge.unwrap_or(0.0),
            p_stalling.unwrap_or(0.0),
            p_exception.unwrap_or(0.0),
            nudge_score.unwrap_or(0.0),
        );
        let raw_json = serde_json::to_string(&json!({
            "choices": answers.choices,
            "nouls": answers.nouls,
            "scores": answers.scores,
        }))
        .ok();

        let id = Uuid::new_v4().to_string();
        let conn = self.conn.lock().unwrap_or_else(|p| p.into_inner());
        let _ = conn.execute(
            "INSERT INTO decision_evals (
                id, day_key, session_id, canonical_repo_id, provider, activity_intent,
                p_advancing, p_refuge, p_stalling, p_exception, nudge_score, nudge_confidence,
                would_nudge, consumed, reason, raw_json, created_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, 0, ?14, ?15, ?16)",
            params![
                id,
                day_key,
                session_id,
                canonical_repo_id,
                answers.provider,
                activity_intent,
                p_advancing,
                p_refuge,
                p_stalling,
                p_exception,
                nudge_score,
                nudge_confidence,
                i32::from(would_nudge),
                reason,
                raw_json,
                Self::now_ms(),
            ],
        );
    }
}

pub(crate) fn focus_decision_questions() -> Vec<GenericDecisionQuestion> {
    vec![
        GenericDecisionQuestion {
            id: "activity_intent".into(),
            prompt: "What best characterizes the user's recent session activity?".into(),
            kind: GenericQuestionKind::Choice(vec![
                (
                    "priority_execution".into(),
                    "Directly executing or completing their declared daily commitment".into(),
                ),
                (
                    "legitimate_day_job".into(),
                    "Urgent or normal day-job engineering/incident work".into(),
                ),
                (
                    "quick_unblocking_fix".into(),
                    "A brief 1-turn bugfix or unblock that is not a prolonged distraction".into(),
                ),
                (
                    "competence_refuge_build".into(),
                    "Prolonged side-project building, polishing, or site redesign while daily commitment is unresolved".into(),
                ),
                (
                    "meta_stalling_intellectualization".into(),
                    "Repeatedly asking models for opinions/analysis on the same dilemma without acting".into(),
                ),
                ("other".into(), "Other normal or intentional work".into()),
            ]),
        },
        GenericDecisionQuestion {
            id: "is_advancing_commitment".into(),
            prompt: "Is the user directly advancing or reporting completion of their declared daily commitment?".into(),
            kind: GenericQuestionKind::Noul,
        },
        GenericDecisionQuestion {
            id: "is_competence_refuge".into(),
            prompt: "Given an unresolved daily commitment, does this sustained activity look like retreating into safe side-project building, automation, or site polishing instead of the commitment?".into(),
            kind: GenericQuestionKind::Noul,
        },
        GenericDecisionQuestion {
            id: "is_multi_model_stalling".into(),
            prompt: "Is the user stalling by repeatedly re-analyzing the same dilemma across turns or models without taking concrete action (distinct from normal technical debugging/architecture review)?".into(),
            kind: GenericQuestionKind::Noul,
        },
        GenericDecisionQuestion {
            id: "is_legitimate_exception".into(),
            prompt: "Does this look like an urgent day-job incident, quick 1-turn fix, completed commitment, or explicitly stated intentional work that should NOT be interrupted?".into(),
            kind: GenericQuestionKind::Noul,
        },
        GenericDecisionQuestion {
            id: "nudge_appropriateness".into(),
            prompt: "Rate from 1 (definitely stay silent) to 5 (high-signal drift where a brief non-preachy 1-sentence check-in helps) how appropriate an interruption is right now.".into(),
            kind: GenericQuestionKind::Score(5),
        },
    ]
}

fn load_commitments_tx(
    tx: &rusqlite::Transaction<'_>,
    cfg: &FocusConfig,
    day_key: &str,
) -> Result<Vec<CommitmentStatus>> {
    load_commitments_conn(tx, cfg, day_key)
}

fn load_commitments_conn(
    conn: &Connection,
    cfg: &FocusConfig,
    day_key: &str,
) -> Result<Vec<CommitmentStatus>> {
    let mut out = Vec::with_capacity(cfg.commitments.len());
    for c in &cfg.commitments {
        let mut stmt = conn.prepare(
            "SELECT action, delta, created_at_ms
             FROM commitment_events
             WHERE day_key = ?1 AND commitment_id = ?2
             ORDER BY created_at_ms ASC, rowid ASC",
        )?;
        let rows = stmt
            .query_map(params![day_key, c.id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, u32>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        let mut state = CommitmentStateKind::Unknown;
        let mut count = 0u32;
        let mut updated_at_ms = None;
        for (action, delta, ts) in rows {
            updated_at_ms = Some(ts);
            match action.as_str() {
                "done" => {
                    count = count.saturating_add(delta);
                    state = CommitmentStateKind::Completed;
                }
                "pending" => {
                    if count == 0 {
                        state = CommitmentStateKind::ConfirmedZero;
                    }
                }
                "reset" => {
                    count = 0;
                    state = CommitmentStateKind::Unknown;
                }
                _ => {}
            }
        }
        out.push(CommitmentStatus {
            id: c.id.clone(),
            label: c.label.clone(),
            daily_target: c.daily_target,
            daily_ceiling: c.daily_ceiling,
            state,
            count,
            updated_at_ms,
        });
    }
    Ok(out)
}

fn load_active_passes_tx(tx: &rusqlite::Transaction<'_>, now_ms: i64) -> Result<Vec<FocusPass>> {
    load_active_passes_conn(tx, now_ms)
}

fn load_active_passes_conn(conn: &Connection, now_ms: i64) -> Result<Vec<FocusPass>> {
    let mut stmt = conn.prepare(
        "SELECT id, scope, target, reason, created_at_ms, expires_at_ms
         FROM passes
         WHERE revoked_at_ms IS NULL AND expires_at_ms > ?1
         ORDER BY expires_at_ms ASC",
    )?;
    let passes = stmt
        .query_map(params![now_ms], |r| {
            let scope_raw: String = r.get(1)?;
            Ok(FocusPass {
                id: r.get(0)?,
                scope: FocusPassScope::parse(&scope_raw).unwrap_or(FocusPassScope::Day),
                target: r.get(2)?,
                reason: r.get(3)?,
                created_at_ms: r.get(4)?,
                expires_at_ms: r.get(5)?,
            })
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(passes)
}

fn apply_sync_event_tx(tx: &rusqlite::Transaction<'_>, ev: &FocusSyncEvent) -> Result<bool> {
    let changed = match ev {
        FocusSyncEvent::Turn {
            event_id,
            device_name,
            day_key,
            harness,
            session_id,
            actor,
            canonical_repo_id,
            decision,
            observed_at_ms,
            ..
        } => tx.execute(
            "INSERT OR IGNORE INTO turns (
                event_id, day_key, device_name, harness, session_id, actor,
                canonical_repo_id, decision, observed_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                event_id,
                day_key,
                device_name,
                harness,
                session_id,
                actor.as_str(),
                canonical_repo_id,
                decision,
                observed_at_ms
            ],
        )?,
        FocusSyncEvent::Commitment {
            event_id,
            day_key,
            commitment_id,
            action,
            delta,
            source,
            note,
            created_at_ms,
            ..
        } => tx.execute(
            "INSERT OR IGNORE INTO commitment_events (
                event_id, day_key, commitment_id, action, delta, source, note, created_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                event_id,
                day_key,
                commitment_id,
                action,
                delta,
                source,
                note,
                created_at_ms
            ],
        )?,
        FocusSyncEvent::Pass {
            id,
            scope,
            target,
            reason,
            created_at_ms,
            expires_at_ms,
            ..
        } => tx.execute(
            "INSERT OR IGNORE INTO passes (
                id, scope, target, reason, created_at_ms, expires_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                id,
                scope.as_str(),
                target,
                reason,
                created_at_ms,
                expires_at_ms
            ],
        )?,
        FocusSyncEvent::PassRevoke {
            id, revoked_at_ms, ..
        } => tx.execute(
            "UPDATE passes SET revoked_at_ms = ?1 WHERE id = ?2 AND revoked_at_ms IS NULL",
            params![revoked_at_ms, id],
        )?,
        FocusSyncEvent::Intervention {
            id,
            day_key,
            harness,
            session_id,
            canonical_repo_id,
            loop_label,
            delivery,
            status,
            reason,
            created_at_ms,
            ..
        } => tx.execute(
            "INSERT OR IGNORE INTO interventions (
                id, day_key, harness, session_id, canonical_repo_id,
                loop_label, delivery, status, reason, created_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                id,
                day_key,
                harness,
                session_id,
                canonical_repo_id,
                loop_label,
                delivery.as_str(),
                status,
                reason,
                created_at_ms
            ],
        )?,
        FocusSyncEvent::Feedback {
            intervention_id,
            verdict,
            ..
        } => {
            let status = format!("feedback_{}", verdict.as_str());
            tx.execute(
                "UPDATE interventions SET status = ?1 WHERE id = ?2",
                params![status, intervention_id],
            )?
        }
    };
    Ok(changed > 0)
}

fn enforce_private_db_perms(db_path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for suffix in ["", "-wal", "-shm"] {
            let p = PathBuf::from(format!("{}{suffix}", db_path.display()));
            if p.exists() {
                let _ = std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;
    use thatthing_protocol::FocusMode;

    fn test_cfg() -> FocusConfig {
        let mut cfg = FocusConfig {
            mode: FocusMode::Active,
            ..Default::default()
        };
        cfg.projects.restricted_repos = vec!["thatthing".into()];
        cfg.commitments[0].daily_target = 1;
        cfg
    }

    #[test]
    fn atomic_budget_allows_only_one_intervention_per_day_and_dedupes_events() {
        let tmp = TempDir::new().unwrap();
        let paths = VaultPaths::from_root(tmp.path());
        paths.ensure_dirs().unwrap();
        let store = FocusStore::open(paths).unwrap();
        let cfg = test_cfg();
        let t0 = 1_700_000_000_000i64;

        let req1 = FocusTurnRequest {
            event_id: "ev-1".into(),
            device_name: None,
            harness: "claude-code".into(),
            session_id: "s1".into(),
            root_session_id: None,
            turn_id: Some("t1".into()),
            actor: FocusActor::Human,
            canonical_repo_id: Some("thatthing".into()),
            cwd: Some("/tmp/thatthing".into()),
            model: Some("claude-sonnet-5-5".into()),
            snippet: None,
            observed_at_ms: t0,
        };
        let (r1, _) = store.record_turn(&cfg, &req1).unwrap();
        assert!(r1.directive.is_none());
        assert_eq!(r1.decision, "below_sustained_threshold");

        // Duplicate event is ignored.
        let (r1_dup, _) = store.record_turn(&cfg, &req1).unwrap();
        assert!(r1_dup.duplicate);

        // Turn 2 after 12 minutes triggers the 1/day nudge.
        let req2 = FocusTurnRequest {
            event_id: "ev-2".into(),
            observed_at_ms: t0 + 12 * 60_000,
            turn_id: Some("t2".into()),
            ..req1.clone()
        };
        let (r2, _) = store.record_turn(&cfg, &req2).unwrap();
        assert!(r2.directive.is_some());

        // Turn 3 in a DIFFERENT session on the same day hits daily_budget_exhausted.
        let req3 = FocusTurnRequest {
            event_id: "ev-3".into(),
            session_id: "s2".into(),
            observed_at_ms: t0 + 25 * 60_000,
            turn_id: Some("t3".into()),
            ..req1
        };
        let (r3, _) = store.record_turn(&cfg, &req3).unwrap();
        assert!(r3.directive.is_none());
        assert_eq!(r3.decision, "daily_budget_exhausted");
    }

    #[test]
    fn commitment_log_is_idempotent_and_transitions_three_states() {
        let tmp = TempDir::new().unwrap();
        let paths = VaultPaths::from_root(tmp.path());
        paths.ensure_dirs().unwrap();
        let store = FocusStore::open(paths).unwrap();
        let cfg = test_cfg();
        let now = FocusStore::now_ms();

        let (_, initial, _, _) = store.status_snapshot(&cfg, now).unwrap();
        assert_eq!(initial[0].state, CommitmentStateKind::Unknown);

        let after_pending = store
            .log_commitment(
                &cfg,
                &FocusLogRequest {
                    commitment_id: None,
                    action: "pending".into(),
                    delta: None,
                    source: None,
                    note: None,
                    event_id: Some("p-1".into()),
                },
                now + 10,
            )
            .unwrap();
        assert_eq!(after_pending[0].state, CommitmentStateKind::ConfirmedZero);

        let done_req = FocusLogRequest {
            commitment_id: None,
            action: "done".into(),
            delta: Some(1),
            source: Some("manual".into()),
            note: Some("sent email".into()),
            event_id: Some("d-1".into()),
        };
        let after_done = store.log_commitment(&cfg, &done_req, now + 20).unwrap();
        assert_eq!(after_done[0].state, CommitmentStateKind::Completed);
        assert_eq!(after_done[0].count, 1);

        // Replaying the same event_id does not double-count.
        let after_replay = store.log_commitment(&cfg, &done_req, now + 30).unwrap();
        assert_eq!(after_replay[0].count, 1);
    }
}
