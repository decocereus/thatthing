use crate::embed::{EmbeddingFields, embedding_hash, embedding_text};
use crate::hybrid::{
    Candidate, QueryPlan, admit_semantic, fts_match_expr, plan_query, rerank, rrf_fuse,
    symbol_anchored,
};
use crate::passage::locate_passage;
use crate::similarity::CenteredLibrary;
use anyhow::{Context, Result};
use base64::Engine as _;
use chrono::{DateTime, Utc};
use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params, params_from_iter};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use thatthing_core::{
    CaptureScan, CaptureScanIssue, VaultPaths, normalize_group_path, normalize_media_category,
    normalize_url_for_dedup, scan_captures,
};
use thatthing_protocol::{
    ActivityRow, CaptureItem, CaptureLink, CaptureType, LinkSource, LinkTargetKind, RelatedHit,
    SearchHit, SpaceCount, SpaceDef,
};

#[derive(Debug, Default, Clone, serde::Serialize)]
pub struct ReindexReport {
    pub indexed: usize,
    pub removed: Vec<String>,
    pub preserved: Vec<String>,
    pub issues: Vec<CaptureScanIssue>,
}

impl ReindexReport {
    pub fn is_clean(&self) -> bool {
        self.issues.is_empty() && self.preserved.is_empty()
    }

    pub fn warnings(&self) -> Vec<String> {
        let mut out: Vec<String> = self.issues.iter().map(ToString::to_string).collect();
        if !self.preserved.is_empty() {
            out.push(format!(
                "kept {} indexed capture(s) whose files could not be read ({}); fix or remove those files, then run `thing reindex`",
                self.preserved.len(),
                self.preserved.join(", ")
            ));
        }
        out
    }
}

fn prefer_indexed_duplicates(scan: &mut CaptureScan, existing: &HashMap<String, String>) {
    for dup in &mut scan.duplicates {
        let id = dup.frontmatter.id.clone();
        if existing.get(&id) != Some(&dup.rel_path) {
            continue;
        }
        let Some(item) = scan.items.iter_mut().find(|item| item.frontmatter.id == id) else {
            continue;
        };
        std::mem::swap(item, dup);
        let kept = item.rel_path.clone();
        let skipped = dup.rel_path.clone();
        for issue in &mut scan.issues {
            if issue.id.as_deref() != Some(id.as_str()) {
                continue;
            }
            if issue.rel_path == kept {
                issue.rel_path = skipped.clone();
            }
            issue.message = format!("id {id} is also used by {kept}; indexing that file instead");
        }
    }
}

#[derive(Debug, Clone)]
pub struct CaptureFilter {
    /// Apply the caller's Space policy before ranking or pagination, including semantic results.
    pub allowed_spaces: Option<Vec<String>>,
    pub space: Option<String>,
    pub capture_type: Option<String>,
    pub pinned_only: bool,
    pub include_archived: bool,
    pub limit: usize,
    pub pinned_first: bool,
    pub group_prefix: Option<String>,
    pub media_category: Option<String>,
}

impl Default for CaptureFilter {
    fn default() -> Self {
        Self {
            allowed_spaces: None,
            space: None,
            capture_type: None,
            pinned_only: false,
            include_archived: false,
            limit: 50,
            pinned_first: false,
            group_prefix: None,
            media_category: None,
        }
    }
}

impl CaptureFilter {
    pub(crate) fn sql(&self, binds: &mut Vec<SqlValue>) -> String {
        let mut sql = String::new();
        if !self.include_archived {
            sql.push_str(" AND c.status != 'archived'");
        }
        if self.pinned_only {
            sql.push_str(" AND c.pinned = 1");
        }
        if let Some(allowed) = &self.allowed_spaces {
            binds.push(SqlValue::Text(
                serde_json::to_string(allowed).expect("strings always serialize"),
            ));
            sql.push_str(&format!(
                " AND c.space IN (SELECT value FROM json_each(?{}))",
                binds.len()
            ));
        }
        if let Some(sp) = self.space.as_deref().filter(|s| !s.is_empty()) {
            binds.push(SqlValue::Text(sp.to_string()));
            sql.push_str(&format!(" AND c.space = ?{}", binds.len()));
        }
        if let Some(ct_raw) = self
            .capture_type
            .as_deref()
            .filter(|s| !s.trim().is_empty())
        {
            let mut parsed_types: Vec<&'static str> = Vec::new();
            for part in ct_raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                match CaptureType::try_parse(part) {
                    Some(t) => {
                        let s = t.as_str();
                        if !parsed_types.contains(&s) {
                            parsed_types.push(s);
                        }
                    }
                    None => {
                        sql.push_str(" AND 0");
                        return sql;
                    }
                }
            }
            if parsed_types.len() == 1 {
                binds.push(SqlValue::Text(parsed_types[0].to_string()));
                sql.push_str(&format!(" AND c.capture_type = ?{}", binds.len()));
            } else if parsed_types.len() > 1 {
                let start = binds.len() + 1;
                for t in &parsed_types {
                    binds.push(SqlValue::Text((*t).to_string()));
                }
                let marks = (start..=binds.len())
                    .map(|i| format!("?{i}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                sql.push_str(&format!(" AND c.capture_type IN ({marks})"));
            }
        }
        if let Some(raw) = self
            .group_prefix
            .as_deref()
            .filter(|s| !s.trim().is_empty())
        {
            match normalize_group_path(raw) {
                Some(group) => {
                    let lo = format!("{group}/");
                    let hi = format!("{group}0");
                    binds.push(SqlValue::Text(group));
                    let i_eq = binds.len();
                    binds.push(SqlValue::Text(lo));
                    let i_lo = binds.len();
                    binds.push(SqlValue::Text(hi));
                    let i_hi = binds.len();
                    sql.push_str(&format!(
                        " AND (c.group_path = ?{i_eq} OR (c.group_path >= ?{i_lo} AND c.group_path < ?{i_hi}))"
                    ));
                }
                None => sql.push_str(" AND 0"),
            }
        }
        if let Some(raw) = self
            .media_category
            .as_deref()
            .filter(|s| !s.trim().is_empty())
        {
            match normalize_media_category(raw) {
                Some(cat) => {
                    binds.push(SqlValue::Text(cat));
                    sql.push_str(&format!(" AND c.media_category = ?{}", binds.len()));
                }
                None => sql.push_str(" AND 0"),
            }
        }
        sql
    }
}

fn escape_like(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

fn link_from_row(
    target: String,
    kind: &str,
    reason: Option<String>,
    source: &str,
    weight: f64,
) -> CaptureLink {
    CaptureLink {
        target,
        target_kind: LinkTargetKind::parse(kind).unwrap_or_default(),
        reason,
        source: LinkSource::parse(source).unwrap_or_default(),
        weight: weight as f32,
    }
}

pub(crate) fn auto_capture_link(
    target: String,
    similarity: f32,
    target_space: &str,
    own_space: &str,
) -> CaptureLink {
    CaptureLink {
        target,
        target_kind: LinkTargetKind::Capture,
        reason: Some(if target_space != own_space {
            format!("similar idea in {target_space}")
        } else {
            "similar capture".to_string()
        }),
        source: LinkSource::Auto,
        weight: similarity.clamp(0.0, 1.0),
    }
}

fn related_order(a: &RelatedHit, b: &RelatedHit) -> std::cmp::Ordering {
    let key = |r: &RelatedHit| {
        (
            r.explicit_link
                .as_ref()
                .map(|l| l.source.rank() as i32 + 1)
                .unwrap_or(0),
            r.explicit_link.as_ref().map(|l| l.weight).unwrap_or(0.0),
            r.similarity.unwrap_or(f32::NEG_INFINITY),
        )
    };
    let (ka, kb) = (key(a), key(b));
    kb.0.cmp(&ka.0)
        .then(kb.1.partial_cmp(&ka.1).unwrap_or(std::cmp::Ordering::Equal))
        .then(kb.2.partial_cmp(&ka.2).unwrap_or(std::cmp::Ordering::Equal))
        .then_with(|| a.hit.id.cmp(&b.hit.id))
}

const HIT_COLUMNS: &str = "c.id, c.capture_type, c.title, c.author, c.space, c.intent, c.tags_json, \
     c.source_url, c.captured_at, c.confidence, c.status, c.body, c.domain, c.thumbnail_url, \
     c.duration_secs, c.word_count, c.summary, c.attachment_path, c.pinned, c.enrichment_status, \
     c.group_path, c.media_category, \
     (SELECT COUNT(*) FROM capture_links l WHERE l.source_id = c.id AND (l.target_kind != 'capture' OR EXISTS (SELECT 1 FROM captures t WHERE t.id = l.target_id AND t.status != 'archived'))) \
       + (SELECT COUNT(*) FROM capture_links l WHERE l.target_id = c.id AND l.target_kind = 'capture' AND EXISTS (SELECT 1 FROM captures s WHERE s.id = l.source_id AND s.status != 'archived')), \
     a.access_count, a.agent_reads, a.last_agent, c.handoffs_json, c.capture_key, c.fact_json, \
     EXISTS (SELECT 1 FROM captures n WHERE n.supersedes = c.id AND n.status != 'archived')";
const HIT_FROM: &str = "captures c LEFT JOIN capture_activity a ON a.capture_id = c.id";
const EXTRA_COL: usize = 30;
const SCHEMA_VERSION: i64 = 4;
const FTS_CANDIDATES: usize = 200;
const FALLBACK_SCAN_THRESHOLD: usize = 40;
const FALLBACK_SCAN_ROWS: usize = 1_500;
const SNIPPET_CHARS: usize = 180;
const FUSED_RECENCY_WEIGHT: f64 = 2e-5;
/// A query that names `tla+`, `c++` or `c#` wants that thing. Fused results without it rank below
/// the ones that have it.
const SYMBOL_MISS_FACTOR: f64 = 0.5;

#[derive(Debug, Clone, Copy)]
pub struct SemanticQuery<'a> {
    pub model: &'a str,
    pub vector: &'a [f32],
    pub floor: f32,
    pub margin: f32,
}

#[derive(Debug, Clone)]
pub struct PendingEmbedding {
    pub capture_id: String,
    pub text: String,
    pub content_hash: String,
}

fn vector_to_blob(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}

fn blob_to_vector(blob: &[u8], dim: usize) -> Option<Vec<f32>> {
    if dim == 0 || dim.checked_mul(4) != Some(blob.len()) {
        return None;
    }
    let vec: Vec<f32> = blob
        .chunks_exact(4)
        .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .collect();
    vec.iter().all(|x| x.is_finite()).then_some(vec)
}

const EMBED_SOURCE_COLUMNS: &str = "c.id, c.title, c.intent, c.tags_json, c.space, c.summary, c.body, c.group_path, c.media_category";

fn embedding_source(r: &rusqlite::Row<'_>) -> rusqlite::Result<(String, String)> {
    let tags: Vec<String> = serde_json::from_str(&r.get::<_, String>(3)?).unwrap_or_default();
    let summary: Option<String> = r.get(5)?;
    let group: Option<String> = r.get(7)?;
    let media_category: Option<String> = r.get(8)?;
    let text = embedding_text(EmbeddingFields {
        title: &r.get::<_, String>(1)?,
        intent: &r.get::<_, String>(2)?,
        tags: &tags,
        space: &r.get::<_, String>(4)?,
        group: group.as_deref(),
        media_category: media_category.as_deref(),
        summary: summary.as_deref(),
        body: &r.get::<_, String>(6)?,
    });
    Ok((r.get(0)?, text))
}

pub struct BrainIndex {
    pub(crate) conn: Connection,
}

impl BrainIndex {
    pub fn open(db_path: impl AsRef<Path>) -> Result<Self> {
        let db_path = db_path.as_ref();
        if let Some(parent) = db_path.parent()
            && !parent.exists()
        {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(db_path)
            .with_context(|| format!("failed to open index db {}", db_path.display()))?;
        // Set busy_timeout before any PRAGMA/DDL so concurrent opens wait instead of returning SQLITE_BUSY.
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        let idx = Self { conn };
        let version: i64 = idx
            .conn
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap_or(0);
        if version < SCHEMA_VERSION {
            idx.conn.pragma_update(None, "journal_mode", "WAL")?;
            idx.conn.pragma_update(None, "synchronous", "NORMAL")?;
            idx.init_schema()?;
            idx.conn
                .pragma_update(None, "user_version", SCHEMA_VERSION)?;
        } else {
            idx.conn.pragma_update(None, "synchronous", "NORMAL")?;
        }
        Ok(idx)
    }

    pub fn open_readonly(db_path: impl AsRef<Path>) -> Result<Self> {
        let db_path = db_path.as_ref();
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = Connection::open_with_flags(db_path, flags)
            .with_context(|| format!("failed to open readonly index db {}", db_path.display()))?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.pragma_update(None, "query_only", "ON")?;
        Ok(Self { conn })
    }

    fn init_schema(&self) -> Result<()> {
        self.conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS captures (
                id TEXT PRIMARY KEY,
                capture_type TEXT NOT NULL,
                title TEXT NOT NULL,
                author TEXT,
                source_url TEXT,
                attachment_path TEXT,
                captured_at TEXT NOT NULL,
                space TEXT NOT NULL,
                intent TEXT NOT NULL,
                tags_json TEXT NOT NULL,
                confidence REAL NOT NULL,
                status TEXT NOT NULL,
                rel_path TEXT NOT NULL,
                body TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_captures_space ON captures(space);
            CREATE INDEX IF NOT EXISTS idx_captures_captured_at ON captures(captured_at DESC);

            CREATE VIRTUAL TABLE IF NOT EXISTS captures_fts USING fts5(
                id UNINDEXED,
                intent,
                title,
                tags,
                space,
                body,
                tokenize = 'porter unicode61'
            );

            CREATE TABLE IF NOT EXISTS capture_embeddings (
                capture_id TEXT PRIMARY KEY,
                model TEXT NOT NULL,
                dim INTEGER NOT NULL,
                content_hash TEXT NOT NULL,
                embedding BLOB NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_capture_embeddings_model ON capture_embeddings(model);

            -- Mirror of every capture's `links` frontmatter, rebuilt from Markdown on reindex.
            CREATE TABLE IF NOT EXISTS capture_links (
                source_id TEXT NOT NULL,
                target_id TEXT NOT NULL,
                target_kind TEXT NOT NULL,
                reason TEXT,
                link_source TEXT NOT NULL,
                weight REAL NOT NULL,
                PRIMARY KEY (source_id, target_id, target_kind)
            );
            CREATE INDEX IF NOT EXISTS idx_capture_links_target ON capture_links(target_id, target_kind);

            -- Local usage telemetry. Never written to Markdown, so reads never cause sync churn.
            CREATE TABLE IF NOT EXISTS capture_activity (
                capture_id TEXT PRIMARY KEY,
                access_count INTEGER NOT NULL DEFAULT 0,
                agent_reads INTEGER NOT NULL DEFAULT 0,
                last_accessed_at TEXT,
                last_agent TEXT
            );

            -- Per-agent read counts so multiple agents reading one capture each keep their own total.
            CREATE TABLE IF NOT EXISTS capture_agent_reads (
                capture_id TEXT NOT NULL,
                agent TEXT NOT NULL,
                read_count INTEGER NOT NULL DEFAULT 0,
                last_read_at TEXT,
                PRIMARY KEY (capture_id, agent)
            );
            CREATE INDEX IF NOT EXISTS idx_capture_agent_reads_agent ON capture_agent_reads(lower(agent));
            "#,
        )?;

        let existing: HashSet<String> = {
            let mut stmt = self.conn.prepare("PRAGMA table_info(captures)")?;
            let rows = stmt.query_map([], |r| r.get::<_, String>(1))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        for (col, decl) in [
            ("author", "TEXT"),
            ("domain", "TEXT"),
            ("thumbnail_url", "TEXT"),
            ("duration_secs", "INTEGER"),
            ("word_count", "INTEGER"),
            ("summary", "TEXT"),
            ("pinned", "INTEGER NOT NULL DEFAULT 0"),
            ("normalized_url", "TEXT"),
            ("enrichment_status", "TEXT"),
            ("embed_hash", "TEXT"),
            ("group_path", "TEXT"),
            ("media_category", "TEXT"),
            ("links_json", "TEXT NOT NULL DEFAULT '[]'"),
            ("handoffs_json", "TEXT NOT NULL DEFAULT '[]'"),
            ("capture_key", "TEXT"),
            ("fact_json", "TEXT"),
            ("supersedes", "TEXT"),
        ] {
            if !existing.contains(col) {
                self.conn
                    .execute(&format!("ALTER TABLE captures ADD COLUMN {col} {decl}"), [])
                    .with_context(|| format!("failed to migrate captures.{col}"))?;
            }
        }
        self.conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_captures_normalized_url ON captures(normalized_url);
             CREATE INDEX IF NOT EXISTS idx_captures_rel_path ON captures(rel_path);
             CREATE INDEX IF NOT EXISTS idx_captures_space_captured ON captures(space, captured_at DESC);
             CREATE INDEX IF NOT EXISTS idx_captures_pinned_captured ON captures(pinned DESC, captured_at DESC);
             CREATE INDEX IF NOT EXISTS idx_captures_group_path ON captures(group_path);
             CREATE INDEX IF NOT EXISTS idx_captures_capture_key ON captures(capture_key);
             CREATE INDEX IF NOT EXISTS idx_captures_supersedes ON captures(supersedes);
             CREATE INDEX IF NOT EXISTS idx_captures_media_category ON captures(media_category);
             CREATE INDEX IF NOT EXISTS idx_capture_activity_last_accessed ON capture_activity(last_accessed_at DESC);",
        )?;

        let missing: Vec<(String, String)> = {
            let mut stmt = self.conn.prepare(
                "SELECT id, source_url FROM captures WHERE normalized_url IS NULL AND source_url IS NOT NULL",
            )?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        if !missing.is_empty() {
            let tx = self.conn.unchecked_transaction()?;
            for (id, url) in missing {
                tx.execute(
                    "UPDATE captures SET normalized_url = ?1 WHERE id = ?2",
                    params![normalize_url_for_dedup(&url), id],
                )?;
            }
            tx.commit()?;
        }

        if !existing.contains("embed_hash") {
            let unhashed: Vec<(String, String)> = {
                let mut stmt = self.conn.prepare(&format!(
                    "SELECT {EMBED_SOURCE_COLUMNS} FROM captures c WHERE c.embed_hash IS NULL"
                ))?;
                let rows = stmt.query_map([], embedding_source)?;
                rows.collect::<rusqlite::Result<_>>()?
            };
            if !unhashed.is_empty() {
                let tx = self.conn.unchecked_transaction()?;
                for (id, text) in unhashed {
                    tx.execute(
                        "UPDATE captures SET embed_hash = ?1 WHERE id = ?2",
                        params![embedding_hash(&text), id],
                    )?;
                }
                tx.commit()?;
            }
        }

        let fts_misaligned: bool = self
            .conn
            .query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM captures_fts f
                    LEFT JOIN captures c ON c.rowid = f.rowid AND c.id = f.id
                    WHERE c.id IS NULL
                 )",
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap_or(0)
            != 0;
        if fts_misaligned {
            let tx = self.conn.unchecked_transaction()?;
            let rows: Vec<(i64, String, String, String, String, String, String)> = {
                let mut stmt = tx.prepare(
                    "SELECT c.rowid, f.id, f.intent, f.title, f.tags, f.space, f.body
                     FROM captures_fts f JOIN captures c ON c.id = f.id",
                )?;
                let mapped = stmt.query_map([], |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                    ))
                })?;
                mapped.collect::<rusqlite::Result<_>>()?
            };
            tx.execute("DELETE FROM captures_fts", [])?;
            let mut ins = tx.prepare(
                "INSERT INTO captures_fts (rowid, id, intent, title, tags, space, body)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            )?;
            for (rowid, id, intent, title, tags, space, body) in rows {
                ins.execute(params![rowid, id, intent, title, tags, space, body])?;
            }
            drop(ins);
            tx.commit()?;
        }
        Ok(())
    }

    pub fn upsert_capture(&self, item: &CaptureItem) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        Self::upsert_capture_inner(&tx, item, false)?;
        tx.commit()?;
        Ok(())
    }

    fn upsert_capture_inner(conn: &Connection, item: &CaptureItem, fresh_bulk: bool) -> Result<()> {
        let fm = &item.frontmatter;
        let group = fm.group.as_deref().and_then(normalize_group_path);
        let media_category = fm
            .media_category
            .as_deref()
            .and_then(normalize_media_category);
        let mut normalized_links = Vec::new();
        let cleaned_incoming: Vec<CaptureLink> = fm
            .links
            .iter()
            .cloned()
            .filter_map(thatthing_core::sanitize_link)
            .filter(|l| !(l.target_kind == LinkTargetKind::Capture && l.target == fm.id))
            .collect();
        thatthing_core::merge_links(&mut normalized_links, cleaned_incoming);

        let tags_json = serde_json::to_string(&fm.tags)?;
        let tags_text = [
            fm.tags.join(" "),
            fm.author.clone().unwrap_or_default(),
            fm.domain.clone().unwrap_or_default(),
            group
                .as_deref()
                .map(|g| g.replace('/', " "))
                .unwrap_or_default(),
            media_category.clone().unwrap_or_default(),
        ]
        .join(" ");
        let handoffs_json = if fm.handoffs.is_empty() {
            "[]".to_string()
        } else {
            serde_json::to_string(&fm.handoffs)?
        };
        let fts_body = match &fm.summary {
            Some(s) if !item.body.contains(s.as_str()) => format!("{s}\n\n{}", item.body),
            _ => item.body.clone(),
        };
        let normalized_url = fm.source_url.as_deref().map(normalize_url_for_dedup);
        let embed_hash = embedding_hash(&embedding_text(EmbeddingFields {
            title: &fm.title,
            intent: &fm.intent,
            tags: &fm.tags,
            space: &fm.space,
            group: group.as_deref(),
            media_category: media_category.as_deref(),
            summary: fm.summary.as_deref(),
            body: &item.body,
        }));

        let rowid: i64 = conn
            .prepare_cached(
                r#"
                INSERT INTO captures (
                    id, capture_type, title, author, source_url, attachment_path,
                    captured_at, space, intent, tags_json, confidence, status, rel_path, body,
                    domain, thumbnail_url, duration_secs, word_count, summary, pinned, normalized_url,
                    enrichment_status, embed_hash, group_path, media_category, links_json, handoffs_json,
                    capture_key, fact_json, supersedes
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14,
                          ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, '[]', ?26, ?27, ?28, ?29)
                ON CONFLICT(id) DO UPDATE SET
                    capture_type = excluded.capture_type,
                    title = excluded.title,
                    author = excluded.author,
                    source_url = excluded.source_url,
                    attachment_path = excluded.attachment_path,
                    captured_at = excluded.captured_at,
                    space = excluded.space,
                    intent = excluded.intent,
                    tags_json = excluded.tags_json,
                    confidence = excluded.confidence,
                    status = excluded.status,
                    rel_path = excluded.rel_path,
                    body = excluded.body,
                    domain = excluded.domain,
                    thumbnail_url = excluded.thumbnail_url,
                    duration_secs = excluded.duration_secs,
                    word_count = excluded.word_count,
                    summary = excluded.summary,
                    pinned = excluded.pinned,
                    normalized_url = excluded.normalized_url,
                    enrichment_status = excluded.enrichment_status,
                    embed_hash = excluded.embed_hash,
                    group_path = excluded.group_path,
                    media_category = excluded.media_category,
                    handoffs_json = excluded.handoffs_json,
                    capture_key = excluded.capture_key,
                    fact_json = excluded.fact_json,
                    supersedes = excluded.supersedes
                RETURNING rowid
                "#,
            )?
            .query_row(
                params![
                    fm.id,
                    fm.capture_type.as_str(),
                    fm.title,
                    fm.author,
                    fm.source_url,
                    fm.attachment_path,
                    fm.captured_at.to_rfc3339(),
                    fm.space,
                    fm.intent,
                    tags_json,
                    fm.confidence,
                    fm.status,
                    item.rel_path,
                    item.body,
                    fm.domain,
                    fm.thumbnail_url,
                    fm.duration_secs.map(|d| d as i64),
                    fm.word_count.map(|w| w as i64),
                    fm.summary,
                    fm.pinned as i64,
                    normalized_url,
                    fm.enrichment_status,
                    embed_hash,
                    group,
                    media_category,
                    handoffs_json,
                    fm.key,
                    fm.fact.as_ref().map(serde_json::to_string).transpose()?,
                    fm.fact.as_ref().and_then(|f| f.supersedes.as_deref()),
                ],
                |r| r.get(0),
            )?;
        conn.prepare_cached(
            "DELETE FROM capture_embeddings WHERE capture_id = ?1 AND content_hash != ?2",
        )?
        .execute(params![fm.id, embed_hash])?;

        if !fresh_bulk {
            conn.prepare_cached("DELETE FROM captures_fts WHERE rowid = ?1")?
                .execute(params![rowid])?;
            conn.prepare_cached("DELETE FROM capture_links WHERE source_id = ?1")?
                .execute(params![fm.id])?;
        }
        conn.prepare_cached(
            "INSERT INTO captures_fts (rowid, id, intent, title, tags, space, body)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        )?
        .execute(params![
            rowid, fm.id, fm.intent, fm.title, tags_text, fm.space, fts_body
        ])?;

        if !normalized_links.is_empty() {
            let mut insert = conn.prepare_cached(
                "INSERT OR REPLACE INTO capture_links (source_id, target_id, target_kind, reason, link_source, weight)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?;
            for link in &normalized_links {
                insert.execute(params![
                    fm.id,
                    link.target,
                    link.target_kind.as_str(),
                    link.reason,
                    link.source.as_str(),
                    f64::from(link.weight),
                ])?;
            }
        }
        Ok(())
    }

    pub fn delete_capture(&self, id: &str) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        if let Some(rowid) = tx
            .query_row(
                "SELECT rowid FROM captures WHERE id = ?1",
                params![id],
                |r| r.get::<_, i64>(0),
            )
            .optional()?
        {
            tx.execute("DELETE FROM captures_fts WHERE rowid = ?1", params![rowid])?;
            tx.execute("DELETE FROM captures WHERE rowid = ?1", params![rowid])?;
        }
        tx.execute(
            "DELETE FROM capture_embeddings WHERE capture_id = ?1",
            params![id],
        )?;
        tx.execute(
            "DELETE FROM capture_links WHERE source_id = ?1 OR (target_id = ?1 AND target_kind = 'capture')",
            params![id],
        )?;
        tx.execute(
            "DELETE FROM capture_activity WHERE capture_id = ?1",
            params![id],
        )?;
        tx.execute(
            "DELETE FROM capture_agent_reads WHERE capture_id = ?1",
            params![id],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn rel_path_for_id(&self, id: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .prepare_cached("SELECT rel_path FROM captures WHERE id = ?1")?
            .query_row(params![id], |r| r.get(0))
            .optional()?)
    }

    pub fn ids_for_rel_path(&self, rel_path: &str) -> Result<Vec<String>> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT id FROM captures WHERE rel_path = ?1")?;
        let rows = stmt.query_map(params![rel_path], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn find_by_source_url(&self, url: &str) -> Result<Option<SearchHit>> {
        let key = normalize_url_for_dedup(url);
        let sql = format!(
            "SELECT {HIT_COLUMNS} FROM {HIT_FROM} WHERE c.normalized_url = ?1
             ORDER BY (c.status = 'archived') ASC, (c.capture_type = 'note') ASC, c.captured_at DESC LIMIT 1"
        );
        let found = self
            .conn
            .query_row(&sql, params![key], |r| row_to_candidate(r, None))
            .optional()?;
        Ok(found.map(|c| finish_hit(c, None, 1.0)))
    }

    pub fn reindex_from_vault(&self, paths: &VaultPaths) -> Result<ReindexReport> {
        let mut scan = scan_captures(paths)?;
        let existing: HashMap<String, String> = {
            let mut stmt = self.conn.prepare("SELECT id, rel_path FROM captures")?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        prefer_indexed_duplicates(&mut scan, &existing);

        let scanned: HashSet<&str> = scan
            .items
            .iter()
            .map(|item| item.frontmatter.id.as_str())
            .collect();
        let mut removed = Vec::new();
        let mut preserved = Vec::new();
        for (id, rel_path) in &existing {
            if scanned.contains(id.as_str()) {
                continue;
            }
            if scan.blocks_removal_of(rel_path) {
                preserved.push(id.clone());
            } else {
                removed.push(id.clone());
            }
        }
        removed.sort();
        preserved.sort();

        let tx = self.conn.unchecked_transaction()?;
        for id in &removed {
            tx.execute(
                "DELETE FROM captures_fts WHERE rowid = (SELECT rowid FROM captures WHERE id = ?1)",
                params![id],
            )?;
            tx.execute("DELETE FROM captures WHERE id = ?1", params![id])?;
            tx.execute(
                "DELETE FROM capture_links WHERE source_id = ?1",
                params![id],
            )?;
        }
        for item in &scan.items {
            Self::upsert_capture_inner(&tx, item, false)?;
        }
        tx.execute(
            "DELETE FROM captures_fts WHERE rowid NOT IN (SELECT rowid FROM captures)",
            [],
        )?;
        tx.execute(
            "DELETE FROM capture_links WHERE source_id NOT IN (SELECT id FROM captures)",
            [],
        )?;
        tx.execute(
            "DELETE FROM capture_embeddings WHERE capture_id NOT IN (SELECT id FROM captures)",
            [],
        )?;
        tx.execute(
            "DELETE FROM capture_activity WHERE capture_id NOT IN (SELECT id FROM captures)",
            [],
        )?;
        tx.execute(
            "DELETE FROM capture_agent_reads WHERE capture_id NOT IN (SELECT id FROM captures)",
            [],
        )?;
        tx.commit()?;

        Ok(ReindexReport {
            indexed: scan.items.len(),
            removed,
            preserved,
            issues: scan.issues,
        })
    }

    pub fn upsert_embedding(
        &self,
        capture_id: &str,
        model: &str,
        content_hash: &str,
        vector: &[f32],
    ) -> Result<bool> {
        self.upsert_embeddings_batch(&[(capture_id, model, content_hash, vector)])
            .map(|n| n > 0)
    }

    pub fn upsert_embeddings_batch(&self, batch: &[(&str, &str, &str, &[f32])]) -> Result<usize> {
        if batch.is_empty() {
            return Ok(0);
        }
        let tx = self.conn.unchecked_transaction()?;
        let mut written = 0usize;
        {
            let mut stmt = tx.prepare_cached(
                "INSERT INTO capture_embeddings (capture_id, model, dim, content_hash, embedding, updated_at)
                 SELECT ?1, ?2, ?3, ?4, ?5, ''
                 WHERE EXISTS (SELECT 1 FROM captures WHERE id = ?1 AND embed_hash = ?4)
                 ON CONFLICT(capture_id) DO UPDATE SET
                    model = excluded.model,
                    dim = excluded.dim,
                    content_hash = excluded.content_hash,
                    embedding = excluded.embedding",
            )?;
            for &(capture_id, model, content_hash, vector) in batch {
                anyhow::ensure!(!vector.is_empty(), "refusing to store an empty embedding");
                anyhow::ensure!(
                    vector.iter().all(|x| x.is_finite()),
                    "embedding has non-finite values"
                );
                let n = stmt.execute(params![
                    capture_id,
                    model,
                    vector.len() as i64,
                    content_hash,
                    vector_to_blob(vector),
                ])?;
                if n > 0 {
                    written += 1;
                }
            }
        }
        tx.commit()?;
        Ok(written)
    }

    pub fn embedding(&self, capture_id: &str) -> Result<Option<(String, Vec<f32>)>> {
        let row: Option<(String, i64, Vec<u8>)> = self
            .conn
            .query_row(
                "SELECT model, dim, embedding FROM capture_embeddings WHERE capture_id = ?1",
                params![capture_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        Ok(row.and_then(|(model, dim, blob)| {
            Some((model, blob_to_vector(&blob, dim.max(0) as usize)?))
        }))
    }

    pub fn embedding_count(&self, model: &str) -> Result<usize> {
        let n: i64 = self
            .conn
            .prepare_cached(
                "SELECT COUNT(*) FROM capture_embeddings e JOIN captures c ON c.id = e.capture_id
                 WHERE c.status != 'archived' AND e.model = ?1 AND e.content_hash = c.embed_hash",
            )?
            .query_row(params![model], |r| r.get(0))?;
        Ok(n as usize)
    }

    pub fn has_any_embeddings(&self) -> Result<bool> {
        let has: i64 = self
            .conn
            .prepare_cached("SELECT EXISTS(SELECT 1 FROM capture_embeddings LIMIT 1)")?
            .query_row([], |r| r.get(0))?;
        Ok(has != 0)
    }

    pub fn embedding_jobs(&self, model: &str, limit: usize) -> Result<Vec<PendingEmbedding>> {
        self.embedding_jobs_for_dim(model, 0, limit)
    }

    pub fn embedding_jobs_for_dim(
        &self,
        model: &str,
        expected_dim: usize,
        limit: usize,
    ) -> Result<Vec<PendingEmbedding>> {
        self.pending_embeddings(
            "1=1",
            expected_dim,
            params![model, limit.min(i64::MAX as usize) as i64],
        )
    }

    pub fn embedding_job(&self, capture_id: &str, model: &str) -> Result<Option<PendingEmbedding>> {
        self.embedding_job_for_dim(capture_id, model, 0)
    }

    pub fn embedding_job_for_dim(
        &self,
        capture_id: &str,
        model: &str,
        expected_dim: usize,
    ) -> Result<Option<PendingEmbedding>> {
        Ok(self
            .pending_embeddings("c.id = ?3", expected_dim, params![model, 1i64, capture_id])?
            .pop())
    }

    fn pending_embeddings(
        &self,
        extra_where: &str,
        expected_dim: usize,
        binds: &[&dyn rusqlite::ToSql],
    ) -> Result<Vec<PendingEmbedding>> {
        let dim_clause = if expected_dim > 0 {
            format!(" OR e.dim != {expected_dim}")
        } else {
            String::new()
        };
        let sql = format!(
            "SELECT {EMBED_SOURCE_COLUMNS} FROM captures c
             LEFT JOIN capture_embeddings e ON e.capture_id = c.id AND e.model = ?1
             WHERE {extra_where} AND (e.capture_id IS NULL OR e.content_hash IS NOT c.embed_hash{dim_clause})
             ORDER BY c.captured_at DESC LIMIT ?2"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(binds, embedding_source)?;
        let mut out = Vec::new();
        for row in rows {
            let (capture_id, text) = row?;
            let content_hash = embedding_hash(&text);
            out.push(PendingEmbedding {
                capture_id,
                text,
                content_hash,
            });
        }
        Ok(out)
    }

    fn semantic_scores(
        &self,
        sq: &SemanticQuery<'_>,
        filter: &CaptureFilter,
    ) -> Result<Vec<(String, f32)>> {
        let dim = sq.vector.len();
        if dim == 0 || !sq.vector.iter().all(|x| x.is_finite()) {
            return Ok(Vec::new());
        }
        let expected_bytes = match dim.checked_mul(4) {
            Some(n) => n,
            None => return Ok(Vec::new()),
        };
        let mut binds = vec![
            SqlValue::Text(sq.model.to_string()),
            SqlValue::Integer(dim as i64),
        ];
        let where_sql = filter.sql(&mut binds);
        let sql = format!(
            "SELECT e.capture_id, e.embedding FROM capture_embeddings e
             JOIN captures c ON c.id = e.capture_id
             WHERE e.model = ?1 AND e.dim = ?2 AND e.content_hash = c.embed_hash{where_sql}"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let mut rows = stmt.query(params_from_iter(binds))?;
        let mut out = Vec::new();
        while let Some(r) = rows.next()? {
            let blob = r.get_ref(1)?.as_blob()?;
            if blob.len() != expected_bytes {
                continue;
            }
            let dot: f32 = blob
                .chunks_exact(4)
                .zip(sq.vector)
                .map(|(b, q)| f32::from_le_bytes([b[0], b[1], b[2], b[3]]) * q)
                .sum();
            if !dot.is_finite() {
                continue;
            }
            out.push((r.get(0)?, dot));
        }
        Ok(out)
    }

    fn candidates_by_ids(&self, ids: &[&str]) -> Result<Vec<Candidate>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut out = Vec::with_capacity(ids.len());
        for chunk in ids.chunks(500) {
            let marks = (1..=chunk.len())
                .map(|i| format!("?{i}"))
                .collect::<Vec<_>>()
                .join(", ");
            let sql = format!("SELECT {HIT_COLUMNS} FROM {HIT_FROM} WHERE c.id IN ({marks})");
            let mut stmt = self.conn.prepare(&sql)?;
            let rows = stmt.query_map(params_from_iter(chunk.iter()), |r| {
                row_to_candidate(r, None)
            })?;
            for row in rows {
                out.push(row?);
            }
        }
        Ok(out)
    }

    fn spaces_by_ids(&self, ids: &[&str]) -> Result<HashMap<String, String>> {
        let mut out = HashMap::with_capacity(ids.len());
        for chunk in ids.chunks(500) {
            if chunk.is_empty() {
                continue;
            }
            let marks = (1..=chunk.len())
                .map(|i| format!("?{i}"))
                .collect::<Vec<_>>()
                .join(", ");
            let sql = format!("SELECT id, space FROM captures WHERE id IN ({marks})");
            let mut stmt = self.conn.prepare(&sql)?;
            let rows = stmt.query_map(params_from_iter(chunk.iter()), |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?;
            for row in rows {
                let (id, space) = row?;
                out.insert(id, space);
            }
        }
        Ok(out)
    }

    pub fn handoffs(&self, capture_id: &str) -> Result<Vec<thatthing_protocol::CaptureHandoff>> {
        let raw: Option<String> = self
            .conn
            .query_row(
                "SELECT handoffs_json FROM captures WHERE id = ?1",
                params![capture_id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(raw
            .map(|r| serde_json::from_str(&r))
            .transpose()?
            .unwrap_or_default())
    }

    pub fn hits_by_ids(&self, ids: &[&str]) -> Result<Vec<SearchHit>> {
        self.focused_hits_by_ids(ids, None)
    }

    pub fn focused_hits_by_ids(&self, ids: &[&str], query: Option<&str>) -> Result<Vec<SearchHit>> {
        let plan = query.map(plan_query);
        let mut by_id: HashMap<String, Candidate> = self
            .candidates_by_ids(ids)?
            .into_iter()
            .map(|c| (c.hit.id.clone(), c))
            .collect();
        Ok(ids
            .iter()
            .filter_map(|id| by_id.remove(*id))
            .map(|c| finish_hit(c, plan.as_ref(), 1.0))
            .collect())
    }

    /// Two devices can each create the same key while offline. The oldest active capture wins.
    pub fn id_for_key(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .prepare_cached(
                "SELECT id FROM captures WHERE capture_key = ?1
                 ORDER BY (status = 'archived') ASC, id ASC LIMIT 1",
            )?
            .query_row(params![key], |r| r.get(0))
            .optional()?)
    }

    pub fn resolve_id(&self, id: &str) -> Result<Option<String>> {
        let id = id.trim();
        if id.is_empty() {
            return Ok(None);
        }
        let exact: Option<String> = self
            .conn
            .prepare_cached("SELECT id FROM captures WHERE id = ?1")?
            .query_row(params![id], |r| r.get(0))
            .optional()?;
        if exact.is_some() {
            return Ok(exact);
        }
        if let Some(keyed) = self.id_for_key(id)? {
            return Ok(Some(keyed));
        }
        let mut stmt = self.conn.prepare_cached(
            "SELECT id FROM captures WHERE id LIKE ?1 ESCAPE '\\' ORDER BY id LIMIT 2",
        )?;
        let matches: Vec<String> = stmt
            .query_map(params![format!("{}%", escape_like(id))], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(if matches.len() == 1 {
            matches.into_iter().next()
        } else {
            None
        })
    }

    pub fn record_access(
        &self,
        capture_id: &str,
        is_agent: bool,
        agent_name: Option<&str>,
    ) -> Result<bool> {
        let agent = if is_agent {
            agent_name.map(str::trim).filter(|a| !a.is_empty())
        } else {
            None
        };
        let now = Utc::now().to_rfc3339();
        let tx = self.conn.unchecked_transaction()?;
        let n = tx.execute(
            "INSERT INTO capture_activity (capture_id, access_count, agent_reads, last_accessed_at, last_agent)
             SELECT ?1, 1, ?2, ?3, ?4 WHERE EXISTS (SELECT 1 FROM captures WHERE id = ?1)
             ON CONFLICT(capture_id) DO UPDATE SET
                access_count = access_count + 1,
                agent_reads = agent_reads + excluded.agent_reads,
                last_accessed_at = excluded.last_accessed_at,
                last_agent = COALESCE(excluded.last_agent, last_agent)",
            params![capture_id, is_agent as i64, now, agent],
        )?;
        if n > 0
            && let Some(agent) = agent
        {
            tx.execute(
                "INSERT INTO capture_agent_reads (capture_id, agent, read_count, last_read_at)
                     VALUES (?1, ?2, 1, ?3)
                     ON CONFLICT(capture_id, agent) DO UPDATE SET
                        read_count = read_count + 1,
                        last_read_at = excluded.last_read_at",
                params![capture_id, agent, now],
            )?;
        }
        tx.commit()?;
        Ok(n > 0)
    }

    /// Unique saves last opened in the past week, at least seven days after capture.
    pub fn revisited_count(&self) -> Result<usize> {
        let cutoff = (Utc::now() - chrono::Duration::days(7)).to_rfc3339();
        Ok(self.conn.query_row(
            "SELECT count(*) FROM capture_activity a JOIN captures c ON c.id = a.capture_id
             WHERE a.last_accessed_at >= ?1 AND julianday(a.last_accessed_at) - julianday(c.captured_at) >= 7",
            [cutoff], |row| row.get(0),
        )?)
    }

    pub fn activity(&self, capture_id: &str) -> Result<(u64, u64)> {
        let row: Option<(i64, i64)> = self
            .conn
            .prepare_cached(
                "SELECT access_count, agent_reads FROM capture_activity WHERE capture_id = ?1",
            )?
            .query_row(params![capture_id], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        Ok(row
            .map(|(a, g)| (a.max(0) as u64, g.max(0) as u64))
            .unwrap_or((0, 0)))
    }

    pub fn list_activity(
        &self,
        capture_id: Option<&str>,
        agent: Option<&str>,
        limit: usize,
    ) -> Result<Vec<ActivityRow>> {
        Ok(self.list_activity_page(capture_id, agent, limit, None)?.0)
    }

    pub fn list_activity_page(
        &self,
        capture_id: Option<&str>,
        agent: Option<&str>,
        limit: usize,
        cursor: Option<&str>,
    ) -> Result<(Vec<ActivityRow>, Option<String>)> {
        let limit = limit.clamp(1, 10_000);
        let mut sql = String::from(
            "SELECT capture_id, access_count, agent_reads, last_accessed_at, last_agent
             FROM capture_activity WHERE 1=1",
        );
        let mut binds: Vec<SqlValue> = Vec::new();
        if let Some(id) = capture_id.map(str::trim).filter(|s| !s.is_empty()) {
            binds.push(SqlValue::Text(id.to_string()));
            sql.push_str(&format!(" AND capture_id = ?{}", binds.len()));
        }
        if let Some(a) = agent.map(str::trim).filter(|s| !s.is_empty()) {
            binds.push(SqlValue::Text(a.to_lowercase()));
            let idx = binds.len();
            sql.push_str(&format!(
                " AND agent_reads > 0 AND (EXISTS (SELECT 1 FROM capture_agent_reads r WHERE r.capture_id = capture_activity.capture_id AND lower(r.agent) = ?{idx}) OR lower(last_agent) = ?{idx})"
            ));
        }
        if let Some(raw_cursor) = cursor.map(str::trim).filter(|s| !s.is_empty()) {
            let cur: ActivityCursor = decode_cursor(raw_cursor)?;
            match cur.t {
                Some(ts) => {
                    binds.push(SqlValue::Text(ts));
                    let t_idx = binds.len();
                    binds.push(SqlValue::Text(cur.i));
                    let i_idx = binds.len();
                    sql.push_str(&format!(
                        " AND (last_accessed_at IS NULL OR last_accessed_at < ?{t_idx} OR (last_accessed_at = ?{t_idx} AND capture_id > ?{i_idx}))"
                    ));
                }
                None => {
                    binds.push(SqlValue::Text(cur.i));
                    let i_idx = binds.len();
                    sql.push_str(&format!(
                        " AND last_accessed_at IS NULL AND capture_id > ?{i_idx}"
                    ));
                }
            }
        }
        binds.push(SqlValue::Integer((limit + 1) as i64));
        sql.push_str(&format!(
            " ORDER BY last_accessed_at IS NULL, last_accessed_at DESC, capture_id ASC LIMIT ?{}",
            binds.len()
        ));
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(binds), |r| {
            Ok(ActivityRow {
                capture_id: r.get(0)?,
                access_count: r.get::<_, i64>(1)?.max(0) as u64,
                agent_reads: r.get::<_, i64>(2)?.max(0) as u64,
                last_accessed_at: r.get(3)?,
                last_agent: r
                    .get::<_, Option<String>>(4)?
                    .map(|a| a.trim().to_string())
                    .filter(|a| !a.is_empty()),
                agent_counts: BTreeMap::new(),
            })
        })?;
        let mut out: Vec<ActivityRow> = rows.collect::<rusqlite::Result<_>>()?;
        let has_more = out.len() > limit;
        if has_more {
            out.truncate(limit);
        }
        if !out.is_empty() {
            let mut by_id: HashMap<&str, usize> = HashMap::with_capacity(out.len());
            for (idx, row) in out.iter().enumerate() {
                by_id.insert(row.capture_id.as_str(), idx);
            }
            let ids: Vec<String> = out.iter().map(|r| r.capture_id.clone()).collect();
            let mut counts_per_idx: Vec<BTreeMap<String, u64>> = vec![BTreeMap::new(); out.len()];
            for chunk in ids.chunks(500) {
                let marks = (1..=chunk.len())
                    .map(|i| format!("?{i}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                let sql = format!(
                    "SELECT capture_id, agent, read_count FROM capture_agent_reads
                     WHERE capture_id IN ({marks}) AND read_count > 0"
                );
                let mut stmt = self.conn.prepare(&sql)?;
                let pairs = stmt.query_map(params_from_iter(chunk.iter()), |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?.max(0) as u64,
                    ))
                })?;
                for pair in pairs {
                    let (cid, name, count) = pair?;
                    if !name.trim().is_empty()
                        && count > 0
                        && let Some(&idx) = by_id.get(cid.as_str())
                    {
                        counts_per_idx[idx].insert(name, count);
                    }
                }
            }
            for (row, map) in out.iter_mut().zip(counts_per_idx) {
                row.agent_counts = map;
            }
        }
        let next_cursor = if has_more {
            out.last().map(|last| {
                encode_cursor(&ActivityCursor {
                    t: last.last_accessed_at.clone(),
                    i: last.capture_id.clone(),
                })
            })
        } else {
            None
        };
        Ok((out, next_cursor))
    }

    pub fn links_for_capture(&self, capture_id: &str) -> Result<Vec<CaptureLink>> {
        let mut out: Vec<CaptureLink> = Vec::new();
        let mut stmt = self.conn.prepare(
            "SELECT l.target_id, l.target_kind, l.reason, l.link_source, l.weight FROM capture_links l
             WHERE l.source_id = ?1
               AND (l.target_kind != 'capture' OR EXISTS (SELECT 1 FROM captures t WHERE t.id = l.target_id AND t.status != 'archived'))
             ORDER BY l.rowid",
        )?;
        let rows = stmt.query_map(params![capture_id], |r| {
            Ok(link_from_row(
                r.get(0)?,
                &r.get::<_, String>(1)?,
                r.get(2)?,
                &r.get::<_, String>(3)?,
                r.get(4)?,
            ))
        })?;
        for row in rows {
            out.push(row?);
        }
        let mut stmt = self.conn.prepare(
            "SELECT l.source_id, l.reason, l.link_source, l.weight FROM capture_links l
             JOIN captures s ON s.id = l.source_id
             WHERE l.target_id = ?1 AND l.target_kind = 'capture' AND l.source_id != ?1 AND s.status != 'archived'
             ORDER BY l.source_id",
        )?;
        let rows = stmt.query_map(params![capture_id], |r| {
            Ok(link_from_row(
                r.get(0)?,
                "capture",
                r.get(1)?,
                &r.get::<_, String>(2)?,
                r.get(3)?,
            ))
        })?;
        for row in rows {
            let link = row?;
            if let Some(existing) = out
                .iter_mut()
                .find(|l| l.target_kind == LinkTargetKind::Capture && l.target == link.target)
            {
                if link.source.rank() > existing.source.rank()
                    || (link.source.rank() == existing.source.rank()
                        && link.weight > existing.weight)
                {
                    *existing = link;
                }
            } else {
                out.push(link);
            }
        }
        Ok(out)
    }

    /// Every current, non-archived embedding of `model`, mean-centered against the library.
    /// See [`CenteredLibrary`] for why raw cosines are not compared directly.
    pub fn centered_library(&self, model: &str) -> Result<CenteredLibrary> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT e.capture_id, e.dim, e.embedding FROM capture_embeddings e
             JOIN captures c ON c.id = e.capture_id
             WHERE e.model = ?1 AND e.content_hash = c.embed_hash AND c.status != 'archived'",
        )?;
        let rows = stmt.query_map(params![model], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, Vec<u8>>(2)?,
            ))
        })?;
        let mut entries = Vec::new();
        for row in rows {
            let (id, dim, blob) = row?;
            if let Some(v) = blob_to_vector(&blob, dim.max(0) as usize) {
                entries.push((id, v));
            }
        }
        Ok(CenteredLibrary::build(model, entries))
    }

    /// Explicit links plus semantic neighbours whose library-relative similarity is at least
    /// `floor` and above the library's 75th percentile.
    /// Every capture-to-capture link as `(source, target, made automatically)`.
    pub(crate) fn capture_link_pairs(&self) -> Result<Vec<(String, String, bool)>> {
        let mut stmt = self.conn.prepare(
            "SELECT source_id, target_id, link_source = 'auto' FROM capture_links
             WHERE target_kind = 'capture' AND source_id != target_id",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub(crate) fn spaces_of(&self, ids: &[String]) -> Result<HashMap<String, String>> {
        let refs: Vec<&str> = ids.iter().map(String::as_str).collect();
        self.spaces_by_ids(&refs)
    }

    pub fn related_captures(
        &self,
        capture_id: &str,
        model: Option<&str>,
        floor: f32,
        limit: usize,
    ) -> Result<Vec<RelatedHit>> {
        let limit = limit.clamp(1, 100);
        let mut by_id: BTreeMap<String, (Option<f32>, Option<CaptureLink>)> = BTreeMap::new();
        for link in self.links_for_capture(capture_id)? {
            if link.target_kind == LinkTargetKind::Capture && link.target != capture_id {
                let target = link.target.clone();
                by_id.entry(target).or_default().1 = Some(link);
            }
        }
        if let Some(model) = model {
            let library = self.centered_library(model)?;
            let bar = library.threshold(floor, crate::similarity::RELATED_PERCENTILE);
            let mut semantic_only = 0;
            for (id, sim) in library.neighbors(capture_id) {
                let strong = !sim.is_nan() && sim >= bar;
                if let Some(entry) = by_id.get_mut(&id) {
                    entry.0 = Some(sim);
                } else if strong && semantic_only < limit * 2 {
                    by_id.insert(id, (Some(sim), None));
                    semantic_only += 1;
                }
            }
        }
        let ids: Vec<&str> = by_id.keys().map(String::as_str).collect();
        let mut out: Vec<RelatedHit> = self
            .candidates_by_ids(&ids)?
            .into_iter()
            .filter(|c| c.hit.status != "archived")
            .filter_map(|c| {
                let (similarity, explicit_link) = by_id.get(&c.hit.id)?.clone();
                let score = similarity
                    .map(f64::from)
                    .or(explicit_link.as_ref().map(|l| f64::from(l.weight)));
                let hit = finish_hit(c, None, score.unwrap_or(1.0));
                Some(RelatedHit {
                    hit,
                    similarity,
                    explicit_link,
                })
            })
            .collect();
        out.sort_by(related_order);
        out.truncate(limit);
        Ok(out)
    }

    /// Automatic links for `capture_id` that it does not already have, best first. See
    /// [`CenteredLibrary::link_targets`] for the rule; `min_similarity` is the model's (or the
    /// user's) minimum library-relative similarity.
    pub fn auto_link_candidates(
        &self,
        capture_id: &str,
        model: &str,
        min_similarity: f32,
        max_links: usize,
    ) -> Result<Vec<CaptureLink>> {
        if max_links == 0 {
            return Ok(Vec::new());
        }
        let Some(space): Option<String> = self
            .conn
            .query_row(
                "SELECT space FROM captures WHERE id = ?1",
                params![capture_id],
                |r| r.get(0),
            )
            .optional()?
        else {
            return Ok(Vec::new());
        };
        let linked: HashSet<String> = self
            .links_for_capture(capture_id)?
            .into_iter()
            .filter(|l| l.target_kind == LinkTargetKind::Capture)
            .map(|l| l.target)
            .collect();
        let library = self.centered_library(model)?;
        let targets: Vec<(String, f32)> = library
            .link_targets(capture_id, min_similarity)
            .into_iter()
            .filter(|(id, _)| !linked.contains(id))
            .take(max_links)
            .collect();
        let ids: Vec<&str> = targets.iter().map(|(id, _)| id.as_str()).collect();
        let spaces = self.spaces_by_ids(&ids)?;
        Ok(targets
            .into_iter()
            .filter_map(|(id, sim)| {
                let other_space = spaces.get(&id)?;
                Some(auto_capture_link(id.clone(), sim, other_space, &space))
            })
            .collect())
    }

    pub fn distinct_groups_by_space(&self) -> Result<BTreeMap<String, Vec<String>>> {
        let mut stmt = self.conn.prepare(
            "SELECT DISTINCT space, group_path FROM captures
             WHERE status != 'archived' AND group_path IS NOT NULL AND group_path != ''
             ORDER BY space, group_path",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for row in rows {
            let (space, group) = row?;
            out.entry(space).or_default().push(group);
        }
        Ok(out)
    }

    pub fn ungrouped_embedded_captures(
        &self,
        space: &str,
        model: &str,
    ) -> Result<Vec<crate::grouping::UngroupedVector>> {
        let mut stmt = self.conn.prepare(
            "SELECT c.id, c.title, c.intent, c.tags_json, e.dim, e.embedding FROM captures c
             JOIN capture_embeddings e ON e.capture_id = c.id
             WHERE c.space = ?1 AND c.status != 'archived' AND (c.group_path IS NULL OR c.group_path = '')
               AND e.model = ?2 AND e.content_hash = c.embed_hash
             ORDER BY c.id",
        )?;
        let rows = stmt.query_map(params![space, model], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, Vec<u8>>(5)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (id, title, intent, tags_json, dim, blob) = row?;
            let Some(vector) = blob_to_vector(&blob, dim.max(0) as usize) else {
                continue;
            };
            let tags = serde_json::from_str(&tags_json).unwrap_or_default();
            out.push(crate::grouping::UngroupedVector {
                id,
                title,
                intent,
                tags,
                vector,
            });
        }
        Ok(out)
    }

    pub fn ungrouped_embedded_count(&self, space: &str, model: &str) -> Result<usize> {
        let n: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM captures c JOIN capture_embeddings e ON e.capture_id = c.id
             WHERE c.space = ?1 AND c.status != 'archived' AND (c.group_path IS NULL OR c.group_path = '')
               AND e.model = ?2 AND e.content_hash = c.embed_hash",
            params![space, model],
            |r| r.get(0),
        )?;
        Ok(n as usize)
    }

    /// Captures `capture_id` qualifies to link to (see [`CenteredLibrary::link_targets`]), with
    /// their library-relative similarity, best first.
    pub fn nearest_neighbors(
        &self,
        capture_id: &str,
        model: &str,
        min_similarity: f32,
        limit: usize,
    ) -> Result<Vec<(SearchHit, f32)>> {
        let neighbors: Vec<(String, f32)> = self
            .centered_library(model)?
            .link_targets(capture_id, min_similarity)
            .into_iter()
            .take(limit)
            .collect();
        let ids: Vec<&str> = neighbors.iter().map(|(id, _)| id.as_str()).collect();
        let mut hits: HashMap<String, SearchHit> = self
            .candidates_by_ids(&ids)?
            .into_iter()
            .map(|c| (c.hit.id.clone(), c.hit))
            .collect();
        Ok(neighbors
            .into_iter()
            .filter_map(|(id, sim)| hits.remove(&id).map(|hit| (hit, sim)))
            .collect())
    }

    pub fn active_capture_ids(&self, ids: &[&str]) -> Result<HashSet<String>> {
        let mut active = HashSet::new();
        for chunk in ids.chunks(500) {
            if chunk.is_empty() {
                continue;
            }
            let placeholders = std::iter::repeat_n("?", chunk.len())
                .collect::<Vec<_>>()
                .join(",");
            let sql = format!(
                "SELECT id FROM captures WHERE status != 'archived' AND id IN ({placeholders})"
            );
            let mut stmt = self.conn.prepare(&sql)?;
            let params: Vec<&dyn rusqlite::ToSql> =
                chunk.iter().map(|id| id as &dyn rusqlite::ToSql).collect();
            let rows = stmt.query_map(params.as_slice(), |r| r.get::<_, String>(0))?;
            for row in rows {
                active.insert(row?);
            }
        }
        Ok(active)
    }

    pub fn count(&self) -> Result<usize> {
        let n: i64 = self
            .conn
            .prepare_cached("SELECT COUNT(*) FROM captures WHERE status != 'archived'")?
            .query_row([], |r| r.get(0))?;
        Ok(n as usize)
    }

    pub fn pinned_count(&self) -> Result<usize> {
        let n: i64 = self
            .conn
            .prepare_cached(
                "SELECT COUNT(*) FROM captures WHERE status != 'archived' AND pinned = 1",
            )?
            .query_row([], |r| r.get(0))?;
        Ok(n as usize)
    }

    pub fn type_counts(&self) -> Result<BTreeMap<String, usize>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT capture_type, COUNT(*) FROM captures WHERE status != 'archived' GROUP BY capture_type",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
        let mut out = BTreeMap::new();
        for row in rows {
            let (t, n) = row?;
            out.insert(t, n as usize);
        }
        Ok(out)
    }

    pub fn list_filtered(&self, filter: &CaptureFilter) -> Result<Vec<SearchHit>> {
        Ok(self.list_filtered_page(filter, None)?.0)
    }

    pub fn list_filtered_page(
        &self,
        filter: &CaptureFilter,
        cursor: Option<&str>,
    ) -> Result<(Vec<SearchHit>, Option<String>)> {
        let limit = filter.limit.clamp(1, 500);
        let mut binds = Vec::new();
        let mut where_sql = filter.sql(&mut binds);
        if let Some(raw_cursor) = cursor.map(str::trim).filter(|s| !s.is_empty()) {
            let cur: CaptureCursor = decode_cursor(raw_cursor)?;
            if cur.pf != filter.pinned_first {
                anyhow::bail!("cursor does not match requested sort order");
            }
            if filter.pinned_first {
                binds.push(SqlValue::Integer(if cur.p { 1 } else { 0 }));
                let p_idx = binds.len();
                binds.push(SqlValue::Text(cur.t));
                let t_idx = binds.len();
                binds.push(SqlValue::Text(cur.i));
                let i_idx = binds.len();
                where_sql.push_str(&format!(
                    " AND (c.pinned < ?{p_idx} OR (c.pinned = ?{p_idx} AND (c.captured_at < ?{t_idx} OR (c.captured_at = ?{t_idx} AND c.id < ?{i_idx}))))"
                ));
            } else {
                binds.push(SqlValue::Text(cur.t));
                let t_idx = binds.len();
                binds.push(SqlValue::Text(cur.i));
                let i_idx = binds.len();
                where_sql.push_str(&format!(
                    " AND (c.captured_at < ?{t_idx} OR (c.captured_at = ?{t_idx} AND c.id < ?{i_idx}))"
                ));
            }
        }
        let order = if filter.pinned_first {
            "c.pinned DESC, c.captured_at DESC, c.id DESC"
        } else {
            "c.captured_at DESC, c.id DESC"
        };
        let sql = format!(
            "SELECT {HIT_COLUMNS} FROM {HIT_FROM} WHERE 1=1{where_sql} ORDER BY {order} LIMIT ?{}",
            binds.len() + 1
        );
        binds.push(SqlValue::Integer((limit + 1) as i64));
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(binds), |r| {
            let raw_ts: String = r.get(8)?;
            Ok((row_to_candidate(r, None)?, raw_ts))
        })?;
        let mut out = Vec::new();
        let mut last_raw_ts: Option<String> = None;
        let mut has_more = false;
        for row in rows {
            let (cand, raw_ts) = row?;
            if out.len() == limit {
                has_more = true;
                break;
            }
            last_raw_ts = Some(raw_ts);
            out.push(finish_hit(cand, None, 1.0));
        }
        let next_cursor = if has_more {
            out.last().zip(last_raw_ts).map(|(last, raw_ts)| {
                encode_cursor(&CaptureCursor {
                    pf: filter.pinned_first,
                    p: last.pinned,
                    t: raw_ts,
                    i: last.id.clone(),
                })
            })
        } else {
            None
        };
        Ok((out, next_cursor))
    }

    pub fn search(
        &self,
        query: &str,
        space: Option<&str>,
        capture_type: Option<&str>,
        limit: usize,
    ) -> Result<Vec<SearchHit>> {
        self.search_filtered(
            query,
            &CaptureFilter {
                space: space.map(str::to_string),
                capture_type: capture_type.map(str::to_string),
                limit,
                ..Default::default()
            },
        )
    }

    pub fn search_filtered(&self, query: &str, filter: &CaptureFilter) -> Result<Vec<SearchHit>> {
        self.search_hybrid(query, filter, None)
    }

    pub fn search_hybrid(
        &self,
        query: &str,
        filter: &CaptureFilter,
        semantic: Option<SemanticQuery<'_>>,
    ) -> Result<Vec<SearchHit>> {
        let limit = filter.limit.clamp(1, 100);
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return self.list_filtered(&CaptureFilter {
                limit,
                ..filter.clone()
            });
        }

        let plan = plan_query(trimmed);
        let lexical = self.lexical_ranked(&plan, filter)?;

        let ranked = match semantic.filter(|sq| !sq.vector.is_empty()) {
            Some(sq) => {
                let anchored = symbol_anchored(&plan, lexical.iter().map(|(_, c)| c));
                self.fuse_semantic(lexical, &sq, filter, limit, anchored.as_ref())?
            }
            None => lexical,
        };
        if !ranked.is_empty() {
            return Ok(ranked
                .into_iter()
                .take(limit)
                .map(|(score, c)| finish_hit(c, Some(&plan), score))
                .collect());
        }
        Ok(self
            .substring_candidates(trimmed, filter, limit)?
            .into_iter()
            .map(|c| finish_hit(c, None, 0.5))
            .collect())
    }

    fn fuse_semantic(
        &self,
        lexical: Vec<(f64, Candidate)>,
        sq: &SemanticQuery<'_>,
        filter: &CaptureFilter,
        limit: usize,
        anchored: Option<&HashSet<String>>,
    ) -> Result<Vec<(f64, Candidate)>> {
        let lexical_ranked: Vec<(String, f64)> = lexical
            .iter()
            .map(|(score, c)| (c.hit.id.clone(), *score))
            .collect();
        let sims = self.semantic_scores(sq, filter)?;
        let admitted = {
            let lexical_set: HashSet<&str> =
                lexical_ranked.iter().map(|(id, _)| id.as_str()).collect();
            admit_semantic(&sims, &lexical_set, sq.floor, sq.margin)
        };
        if admitted.is_empty() {
            return Ok(lexical);
        }
        let mut fused = rrf_fuse(&lexical_ranked, &admitted, sq.floor, sq.margin);
        fused.truncate((limit * 3).max(200));

        let mut pool: HashMap<String, Candidate> = lexical
            .into_iter()
            .map(|(_, c)| (c.hit.id.clone(), c))
            .collect();
        let missing: Vec<&str> = fused
            .iter()
            .map(|(id, _)| id.as_str())
            .filter(|id| !pool.contains_key(*id))
            .collect();
        for c in self.candidates_by_ids(&missing)? {
            pool.insert(c.hit.id.clone(), c);
        }

        let now = Utc::now();
        let mut scored: Vec<(f64, Candidate)> = fused
            .into_iter()
            .filter_map(|(id, rrf)| {
                let c = pool.remove(&id)?;
                let mut score = if c.hit.pinned { rrf * 1.15 } else { rrf };
                if anchored.is_some_and(|ids| !ids.contains(&id)) {
                    score *= SYMBOL_MISS_FACTOR;
                }
                let age_days = (now - c.hit.captured_at).num_seconds().max(0) as f64 / 86_400.0;
                score += FUSED_RECENCY_WEIGHT * (-age_days / 60.0).exp();
                Some((score, c))
            })
            .collect();
        scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
        Ok(scored)
    }

    fn lexical_ranked(
        &self,
        plan: &QueryPlan,
        filter: &CaptureFilter,
    ) -> Result<Vec<(f64, Candidate)>> {
        let mut candidates: Vec<Candidate> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();

        let match_expr = fts_match_expr(plan);
        if !match_expr.is_empty() {
            let mut binds = vec![SqlValue::Text(match_expr)];
            let where_sql = filter.sql(&mut binds);
            let sql = format!(
                "SELECT {HIT_COLUMNS}, -bm25(captures_fts, 0.0, 4.0, 2.5, 2.0, 1.5, 1.0) AS rank_score
                 FROM captures_fts JOIN captures c ON c.rowid = captures_fts.rowid
                 LEFT JOIN capture_activity a ON a.capture_id = c.id
                 WHERE captures_fts MATCH ?1{where_sql}
                 ORDER BY rank_score DESC LIMIT {FTS_CANDIDATES}"
            );
            let mut stmt = self.conn.prepare(&sql)?;
            let rows = stmt.query_map(params_from_iter(binds), |r| {
                let score: f64 = r.get(EXTRA_COL)?;
                row_to_candidate(r, Some(score.max(0.0)))
            })?;
            for row in rows {
                let c = row?;
                if seen.insert(c.hit.id.clone()) {
                    candidates.push(c);
                }
            }
        }

        if candidates.len() < FALLBACK_SCAN_THRESHOLD {
            let mut binds = Vec::new();
            let where_sql = filter.sql(&mut binds);
            let sql = format!(
                "SELECT {HIT_COLUMNS} FROM {HIT_FROM} WHERE 1=1{where_sql}
                 ORDER BY c.captured_at DESC LIMIT {FALLBACK_SCAN_ROWS}"
            );
            let mut stmt = self.conn.prepare(&sql)?;
            let rows = stmt.query_map(params_from_iter(binds), |r| row_to_candidate(r, None))?;
            for row in rows {
                let c = row?;
                if seen.insert(c.hit.id.clone()) {
                    candidates.push(c);
                }
            }
        }

        Ok(rerank(plan, candidates, Utc::now()))
    }

    fn substring_candidates(
        &self,
        query: &str,
        filter: &CaptureFilter,
        limit: usize,
    ) -> Result<Vec<Candidate>> {
        let like = format!("%{}%", escape_like(&query.to_lowercase()));
        let mut binds = vec![SqlValue::Text(like)];
        let where_sql = filter.sql(&mut binds);
        let sql = format!(
            "SELECT {HIT_COLUMNS} FROM {HIT_FROM}
             WHERE (lower(c.intent) LIKE ?1 ESCAPE '\\' OR lower(c.title) LIKE ?1 ESCAPE '\\'
                    OR lower(c.body) LIKE ?1 ESCAPE '\\' OR lower(c.tags_json) LIKE ?1 ESCAPE '\\'
                    OR lower(coalesce(c.source_url, '')) LIKE ?1 ESCAPE '\\'){where_sql}
             ORDER BY c.captured_at DESC LIMIT ?{}",
            binds.len() + 1
        );
        binds.push(SqlValue::Integer(limit as i64));
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(binds), |r| row_to_candidate(r, None))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn space_counts(&self, spaces: &[SpaceDef]) -> Result<Vec<SpaceCount>> {
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        let mut stmt = self.conn.prepare(
            "SELECT space, COUNT(*) FROM captures WHERE status != 'archived' GROUP BY space",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
        for row in rows {
            let (sp, n) = row?;
            counts.insert(sp, n as usize);
        }

        let mut result = Vec::new();
        for sp in spaces {
            let count = counts.remove(&sp.slug).unwrap_or(0);
            result.push(SpaceCount {
                slug: sp.slug.clone(),
                name: sp.name.clone(),
                description: sp.description.clone(),
                count,
            });
        }
        for (slug, count) in counts {
            result.push(SpaceCount {
                name: slug.clone(),
                slug,
                description: String::new(),
                count,
            });
        }
        Ok(result)
    }
}

fn row_to_candidate(r: &rusqlite::Row<'_>, fts_score: Option<f64>) -> rusqlite::Result<Candidate> {
    let tags_json: String = r.get(6)?;
    let tags: Vec<String> = serde_json::from_str(&tags_json).unwrap_or_default();
    let captured_raw: String = r.get(8)?;
    let captured_at = DateTime::parse_from_rfc3339(&captured_raw)
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now());
    let body: String = r.get(11)?;
    Ok(Candidate {
        hit: SearchHit {
            id: r.get(0)?,
            capture_type: CaptureType::parse(&r.get::<_, String>(1)?),
            title: r.get(2)?,
            author: r.get(3)?,
            space: r.get(4)?,
            intent: r.get(5)?,
            tags,
            source_url: r.get(7)?,
            captured_at,
            confidence: r.get::<_, f64>(9)? as f32,
            status: r.get(10)?,
            score: 0.0,
            snippet: String::new(),
            domain: r.get(12)?,
            thumbnail_url: r.get(13)?,
            duration_secs: r.get::<_, Option<i64>>(14)?.map(|d| d.max(0) as u64),
            word_count: r.get::<_, Option<i64>>(15)?.map(|w| w.max(0) as usize),
            summary: r.get(16)?,
            attachment_path: r.get(17)?,
            pinned: r.get::<_, Option<i64>>(18)?.unwrap_or(0) != 0,
            enrichment_status: r.get(19)?,
            group: r.get(20)?,
            media_category: r.get(21)?,
            link_count: r
                .get::<_, Option<i64>>(22)?
                .filter(|n| *n > 0)
                .map(|n| n as usize),
            access_count: r
                .get::<_, Option<i64>>(23)?
                .filter(|n| *n > 0)
                .map(|n| n as u64),
            agent_reads: r
                .get::<_, Option<i64>>(24)?
                .filter(|n| *n > 0)
                .map(|n| n as u64),
            last_agent: r
                .get::<_, Option<String>>(25)?
                .map(|a| a.trim().to_string())
                .filter(|a| !a.is_empty()),
            last_handoff: r
                .get::<_, Option<String>>(26)?
                .filter(|s| s.len() > 2)
                .and_then(|s| {
                    serde_json::from_str::<Vec<thatthing_protocol::CaptureHandoff>>(&s).ok()
                })
                .and_then(|mut v| v.pop()),
            source_anchor: None,
            key: r.get(27)?,
            fact: r
                .get::<_, Option<String>>(28)?
                .and_then(|s| serde_json::from_str(&s).ok()),
            superseded: r.get(29)?,
        },
        body,
        fts_score,
    })
}

#[derive(serde::Serialize, serde::Deserialize)]
struct CaptureCursor {
    pf: bool,
    p: bool,
    t: String,
    i: String,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct ActivityCursor {
    t: Option<String>,
    i: String,
}

fn encode_cursor<T: serde::Serialize>(cursor: &T) -> String {
    let bytes = serde_json::to_vec(cursor).unwrap_or_default();
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

fn decode_cursor<T: serde::de::DeserializeOwned>(raw: &str) -> Result<T> {
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(raw.as_bytes())
        .map_err(|_| anyhow::anyhow!("invalid pagination cursor"))?;
    serde_json::from_slice(&bytes).map_err(|_| anyhow::anyhow!("invalid pagination cursor"))
}

fn finish_hit(c: Candidate, plan: Option<&QueryPlan>, score: f64) -> SearchHit {
    let mut hit = c.hit;
    hit.score = score;
    let located = plan.and_then(|p| {
        locate_passage(
            &c.body,
            p,
            SNIPPET_CHARS,
            &hit.capture_type,
            hit.source_url.as_deref(),
        )
    });
    match located {
        Some(found) => {
            hit.snippet = found.snippet;
            hit.source_anchor = Some(found.anchor);
        }
        None => {
            hit.snippet = hit
                .summary
                .clone()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| make_snippet(&c.body, SNIPPET_CHARS));
        }
    }
    hit
}

fn make_snippet(body: &str, max_chars: usize) -> String {
    let content_lines: Vec<&str> = body
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#') && !line.starts_with("```"))
        .collect();

    let joined = if content_lines.is_empty() {
        thatthing_core::collapse_whitespace(body)
    } else {
        content_lines.join(" ")
    };

    thatthing_core::truncate_chars(&joined, max_chars)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::embedding_text_and_hash;
    use tempfile::TempDir;
    use thatthing_core::{init_vault, save_capture_item, write_capture};
    use thatthing_protocol::CaptureRequest;

    fn vault() -> (TempDir, VaultPaths) {
        let tmp = TempDir::new().unwrap();
        let cfg = init_vault(tmp.path()).unwrap();
        let paths = VaultPaths::from_root(&cfg.vault_dir);
        (tmp, paths)
    }

    fn cap(
        paths: &VaultPaths,
        title: &str,
        intent: &str,
        content: &str,
        space: &str,
        tags: &[&str],
    ) -> CaptureItem {
        write_capture(
            paths,
            &CaptureRequest {
                content: content.into(),
                intent: intent.into(),
                title: Some(title.into()),
                tags: tags.iter().map(|t| t.to_string()).collect(),
                ..Default::default()
            },
            space.into(),
            vec![],
            0.9,
        )
        .unwrap()
    }

    #[test]
    fn boosted_fts_recalls_video_editing_inspo() {
        let (_tmp, paths) = vault();

        let c1 = write_capture(
            &paths,
            &CaptureRequest {
                content: "https://youtube.com/watch?v=hook123".into(),
                intent: "save this video and show me when I ask for video editing inspiration"
                    .into(),
                title: Some("Insane 3-second retention hook edit".into()),
                author: Some("Creator".into()),
                tags: vec!["pacing".into(), "hooks".into()],
                ..Default::default()
            },
            "video-editing".into(),
            vec!["inspiration".into()],
            0.94,
        )
        .unwrap();

        let _c2 = write_capture(
            &paths,
            &CaptureRequest {
                content: "https://x.com/user/status/999 cold email framework".into(),
                intent: "outreach script for agency leads".into(),
                title: Some("Agency cold email tweet".into()),
                tags: vec!["sales".into()],
                ..Default::default()
            },
            "agency".into(),
            vec![],
            0.88,
        )
        .unwrap();

        let idx = BrainIndex::open(&paths.index_db).unwrap();
        let report = idx.reindex_from_vault(&paths).unwrap();
        assert_eq!(report.indexed, 2);
        assert!(report.is_clean());

        let hits = idx
            .search("show me my video editing inspiration", None, None, 5)
            .unwrap();
        assert!(!hits.is_empty());
        assert_eq!(hits[0].id, c1.frontmatter.id);
        assert_eq!(hits[0].author.as_deref(), Some("Creator"));
        assert_eq!(hits[0].domain.as_deref(), Some("youtube.com"));
        assert!((hits[0].confidence - 0.94).abs() < 0.01);
    }

    #[test]
    fn snippet_skips_headings_and_code_fences() {
        let body = "# Notes\n```\nlet x = 1;\n```\n\nOne of the first brands I edited videos for was a Japanese restaurant.";
        let snip = make_snippet(body, 80);
        assert!(snip.contains("One of the first brands"));
        assert!(!snip.contains("# Notes"));
    }

    fn corpus(paths: &VaultPaths) -> Vec<CaptureItem> {
        vec![
            cap(
                paths,
                "Typography scale for landing pages",
                "use when designing marketing site hero sections",
                "A modular type scale keeps headings and body text harmonious across breakpoints.",
                "building",
                &["design"],
            ),
            cap(
                paths,
                "Cold email teardown",
                "agency outreach templates",
                "Three-line cold emails with a specific observation convert better than long pitches.",
                "agency",
                &["sales"],
            ),
            cap(
                paths,
                "Retention editing breakdown",
                "video pacing reference for shorts",
                "Cut every pause, add a pattern interrupt every four seconds, and open with the payoff.",
                "video-editing",
                &["hooks"],
            ),
            cap(
                paths,
                "Rust async runtime internals",
                "deep dive for thing daemon work",
                "Tokio schedules tasks with a work-stealing scheduler across worker threads.",
                "building",
                &["rust"],
            ),
            cap(
                paths,
                "Sourdough starter guide",
                "weekend baking",
                "Feed the starter twice a day with equal parts flour and water by weight.",
                "personal",
                &[],
            ),
        ]
    }

    #[test]
    fn fuzzy_typos_still_find_the_right_capture() {
        let (_tmp, paths) = vault();
        let items = corpus(&paths);
        let idx = BrainIndex::open(&paths.index_db).unwrap();
        idx.reindex_from_vault(&paths).unwrap();

        for (q, want) in [
            ("typograpy", 0),
            ("retension edting", 2),
            ("sourdugh", 4),
            ("tokio schedular", 3),
            ("coldemail", 1),
        ] {
            let hits = idx.search(q, None, None, 3).unwrap();
            assert!(!hits.is_empty(), "no hits for {q:?}");
            assert_eq!(
                hits[0].id,
                items[want].frontmatter.id,
                "query {q:?} ranked {:?}",
                hits.iter().map(|h| &h.title).collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn concept_expansion_and_multi_concept_queries() {
        let (_tmp, paths) = vault();
        let items = corpus(&paths);
        let idx = BrainIndex::open(&paths.index_db).unwrap();
        idx.reindex_from_vault(&paths).unwrap();

        let hits = idx
            .search("good hooks for my reels", None, None, 5)
            .unwrap();
        assert_eq!(hits[0].id, items[2].frontmatter.id);

        let hits = idx.search("ui", None, None, 5).unwrap();
        assert_eq!(hits[0].id, items[0].frontmatter.id);

        let hits = idx.search("work-stealing", None, None, 5).unwrap();
        assert_eq!(hits[0].id, items[3].frontmatter.id);
        assert!(
            hits[0].snippet.contains("work-stealing"),
            "{}",
            hits[0].snippet
        );

        assert!(idx.search("zxqv", None, None, 5).unwrap().is_empty());
    }

    #[test]
    fn search_hits_point_at_the_matching_transcript_passage() {
        let (_tmp, paths) = vault();
        let url = "https://www.youtube.com/watch?v=dQw4w9WgXcQ";
        let mut video = cap(
            &paths,
            "Hook masterclass",
            "editing reference",
            url,
            "video-editing",
            &[],
        );
        video.frontmatter.capture_type = CaptureType::Video;
        video.frontmatter.source_url = Some(url.into());
        video.body = "Hook masterclass — by Editor\n\n## Transcript\n\n[00:00] welcome back\n\n\
                      [02:05] the zebrafish cold open keeps viewers watching"
            .into();
        save_capture_item(&paths, &video).unwrap();
        let note = cap(
            &paths,
            "Plain note",
            "misc",
            "Nothing to see here.",
            "personal",
            &[],
        );
        let idx = BrainIndex::open(&paths.index_db).unwrap();
        idx.reindex_from_vault(&paths).unwrap();

        let hits = idx.search("zebrafish", None, None, 5).unwrap();
        assert_eq!(hits[0].id, video.frontmatter.id);
        assert_eq!(
            hits[0].snippet,
            "the zebrafish cold open keeps viewers watching"
        );
        assert_eq!(
            hits[0].source_anchor,
            Some(thatthing_protocol::SourceAnchor {
                line: 7,
                end_line: 7,
                seconds: Some(125),
                url: Some(format!("{url}&t=125s")),
            })
        );
        let json = serde_json::to_value(&hits[0]).unwrap();
        assert_eq!(json["source_anchor"]["seconds"], 125);

        let listed = idx.hits_by_ids(&[note.frontmatter.id.as_str()]).unwrap();
        assert_eq!(listed[0].source_anchor, None);
        let json = serde_json::to_value(&listed[0]).unwrap();
        assert!(json.get("source_anchor").is_none());
    }

    #[test]
    fn pins_boost_and_filter() {
        let (_tmp, paths) = vault();
        let mut a = cap(
            &paths,
            "Hook ideas A",
            "hooks for shorts",
            "hook list one",
            "video-editing",
            &[],
        );
        a.frontmatter.captured_at = Utc::now() - chrono::Duration::days(3);
        save_capture_item(&paths, &a).unwrap();
        let b = cap(
            &paths,
            "Hook ideas B",
            "hooks for shorts",
            "hook list one",
            "video-editing",
            &[],
        );
        let idx = BrainIndex::open(&paths.index_db).unwrap();
        idx.reindex_from_vault(&paths).unwrap();

        let hits = idx.search("hook ideas", None, None, 5).unwrap();
        assert_eq!(hits[0].id, b.frontmatter.id);

        a.frontmatter.pinned = true;
        save_capture_item(&paths, &a).unwrap();
        idx.upsert_capture(&a).unwrap();
        let hits = idx.search("hook ideas", None, None, 5).unwrap();
        assert_eq!(hits[0].id, a.frontmatter.id);
        assert!(hits[0].pinned);

        let pinned = idx
            .search_filtered(
                "hook",
                &CaptureFilter {
                    pinned_only: true,
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(pinned.len(), 1);
        let listed = idx
            .list_filtered(&CaptureFilter {
                pinned_only: true,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(listed.len(), 1);
        let pinned_first = idx
            .list_filtered(&CaptureFilter {
                pinned_first: true,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(pinned_first[0].id, a.frontmatter.id);
        assert_eq!(idx.pinned_count().unwrap(), 1);
        assert_eq!(idx.type_counts().unwrap().get("note"), Some(&2));
    }

    #[test]
    fn url_dedup_lookup_and_delete() {
        let (_tmp, paths) = vault();
        let item = write_capture(
            &paths,
            &CaptureRequest {
                content: "https://youtu.be/dQw4w9WgXcQ?si=share".into(),
                intent: "classic".into(),
                ..Default::default()
            },
            "inbox".into(),
            vec![],
            0.5,
        )
        .unwrap();
        let idx = BrainIndex::open(&paths.index_db).unwrap();
        idx.upsert_capture(&item).unwrap();

        let found = idx
            .find_by_source_url("https://www.youtube.com/watch?v=dQw4w9WgXcQ&utm_source=x")
            .unwrap()
            .unwrap();
        assert_eq!(found.id, item.frontmatter.id);
        assert!(
            idx.find_by_source_url("https://youtube.com/watch?v=other")
                .unwrap()
                .is_none()
        );

        idx.delete_capture(&item.frontmatter.id).unwrap();
        assert_eq!(idx.count().unwrap(), 0);
        assert!(idx.search("classic", None, None, 5).unwrap().is_empty());
        assert!(
            idx.find_by_source_url("https://youtu.be/dQw4w9WgXcQ")
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn migrates_legacy_database_in_place() {
        let tmp = TempDir::new().unwrap();
        let db = tmp.path().join("legacy.sqlite");
        {
            let conn = Connection::open(&db).unwrap();
            conn.execute_batch(
                "CREATE TABLE captures (id TEXT PRIMARY KEY, capture_type TEXT NOT NULL, title TEXT NOT NULL,
                    source_url TEXT, attachment_path TEXT, captured_at TEXT NOT NULL, space TEXT NOT NULL,
                    intent TEXT NOT NULL, tags_json TEXT NOT NULL, confidence REAL NOT NULL, status TEXT NOT NULL,
                    rel_path TEXT NOT NULL, body TEXT NOT NULL);
                 INSERT INTO captures VALUES ('01OLD', 'link', 'Old link', 'https://www.example.com/a/?utm_source=x', NULL,
                    '2024-01-01T00:00:00+00:00', 'inbox', 'keep', '[]', 0.5, 'active', 'captures/old.md', 'body');",
            )
            .unwrap();
        }
        let idx = BrainIndex::open(&db).unwrap();
        let hit = idx
            .find_by_source_url("https://example.com/a")
            .unwrap()
            .unwrap();
        assert_eq!(hit.id, "01OLD");
        assert!(!hit.pinned && hit.enrichment_status.is_none() && hit.group.is_none());
        let jobs = idx.embedding_jobs("m", 10).unwrap();
        assert_eq!(jobs.len(), 1);
        assert!(jobs[0].text.starts_with("Old link\nkeep"));
        assert!(
            idx.upsert_embedding("01OLD", "m", &jobs[0].content_hash, &[1.0])
                .unwrap()
        );
        assert!(idx.record_access("01OLD", false, None).unwrap());
        assert_eq!(idx.activity("01OLD").unwrap(), (1, 0));
        assert_eq!(
            idx.list_filtered(&CaptureFilter {
                limit: 10,
                ..Default::default()
            })
            .unwrap()
            .len(),
            1
        );
        drop(idx);
        BrainIndex::open(&db).unwrap();
    }

    use crate::embed::SemanticEngine;
    use crate::embed::tests::ConceptEmbedder;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn concept_engine() -> (Arc<ConceptEmbedder>, SemanticEngine) {
        let e = Arc::new(ConceptEmbedder {
            calls: AtomicUsize::new(0),
        });
        (e.clone(), SemanticEngine::new(e))
    }

    fn concept_corpus(paths: &VaultPaths) -> Vec<CaptureItem> {
        vec![
            cap(
                paths,
                "Late night homepage draft for SaaS launch",
                "rewrite before shipping",
                "Headline options and a punchier subhead.",
                "building",
                &[],
            ),
            cap(
                paths,
                "Fast jump cut pacing and audience retention",
                "for my next short",
                "Open on the payoff, trim every pause.",
                "video-editing",
                &[],
            ),
            cap(
                paths,
                "Rust async mutex deadlock debugging guide",
                "daemon work",
                "Never hold a guard across an await point.",
                "building",
                &[],
            ),
            cap(
                paths,
                "Homemade sourdough bread fermentation recipe",
                "weekend",
                "Feed the starter twice a day.",
                "personal",
                &[],
            ),
            cap(
                paths,
                "Pricing table teardown",
                "plans and tiers",
                "Three columns, annual toggle, highlighted middle plan.",
                "building",
                &[],
            ),
        ]
    }

    async fn semantic_search(
        engine: &SemanticEngine,
        idx: &BrainIndex,
        q: &str,
        filter: &CaptureFilter,
    ) -> Vec<SearchHit> {
        let v = engine.query_vector(q).await.unwrap();
        idx.search_hybrid(q, filter, Some(engine.semantic_query(&v)))
            .unwrap()
    }

    #[test]
    fn vectors_roundtrip_as_little_endian_blobs() {
        let v = vec![0.5f32, -1.25, 3.0e-7, 1.0];
        let blob = vector_to_blob(&v);
        assert_eq!(blob.len(), 16);
        assert_eq!(&blob[..4], &0.5f32.to_le_bytes());
        assert_eq!(blob_to_vector(&blob, 4).unwrap(), v);
        assert!(blob_to_vector(&blob, 3).is_none());
        assert!(blob_to_vector(&blob[..15], 4).is_none());
    }

    #[test]
    fn embedding_crud_guards_hash_and_cleans_up_on_delete() {
        let (_tmp, paths) = vault();
        let item = cap(
            &paths,
            "Pricing grid",
            "reference",
            "three tiers",
            "building",
            &[],
        );
        let id = item.frontmatter.id.clone();
        let idx = BrainIndex::open(&paths.index_db).unwrap();
        idx.upsert_capture(&item).unwrap();

        let job = idx.embedding_job(&id, "m1").unwrap().unwrap();
        assert_eq!(job.content_hash, embedding_text_and_hash(&item).1);
        assert!(
            !idx.upsert_embedding(&id, "m1", "stale-hash", &[1.0, 0.0])
                .unwrap()
        );
        assert!(
            !idx.upsert_embedding("missing", "m1", &job.content_hash, &[1.0, 0.0])
                .unwrap()
        );
        assert!(
            idx.upsert_embedding(&id, "m1", &job.content_hash, &[0.6, 0.8])
                .unwrap()
        );
        assert_eq!(
            idx.embedding(&id).unwrap(),
            Some(("m1".to_string(), vec![0.6, 0.8]))
        );
        assert_eq!(idx.embedding_count("m1").unwrap(), 1);
        assert!(idx.embedding_job(&id, "m1").unwrap().is_none());
        assert!(idx.embedding_job(&id, "m2").unwrap().is_some());
        assert_eq!(idx.embedding_count("m2").unwrap(), 0);
        assert!(
            idx.upsert_embedding(&id, "m1", &job.content_hash, &[])
                .is_err()
        );

        idx.delete_capture(&id).unwrap();
        assert!(idx.embedding(&id).unwrap().is_none());
        assert_eq!(idx.embedding_count("m1").unwrap(), 0);
    }

    #[tokio::test]
    async fn content_change_invalidates_and_reembeds() {
        let (_tmp, paths) = vault();
        let items = concept_corpus(&paths);
        let idx = BrainIndex::open(&paths.index_db).unwrap();
        idx.reindex_from_vault(&paths).unwrap();
        let (embedder, engine) = concept_engine();

        assert_eq!(engine.backfill(&paths.index_db).await.unwrap(), 5);
        assert_eq!(idx.embedding_count("test-concepts").unwrap(), 5);
        assert_eq!(engine.backfill(&paths.index_db).await.unwrap(), 0);
        assert_eq!(embedder.calls.load(Ordering::SeqCst), 5);

        let mut sourdough = items[3].clone();
        sourdough.frontmatter.pinned = true;
        idx.upsert_capture(&sourdough).unwrap();
        assert_eq!(idx.embedding_count("test-concepts").unwrap(), 5);

        sourdough.frontmatter.title = "Pricing experiments for the bakery".into();
        idx.upsert_capture(&sourdough).unwrap();
        assert_eq!(idx.embedding_count("test-concepts").unwrap(), 4);
        let id = &sourdough.frontmatter.id;
        assert!(engine.embed_capture(&paths.index_db, id).await.unwrap());
        assert!(!engine.embed_capture(&paths.index_db, id).await.unwrap());
        assert_eq!(embedder.calls.load(Ordering::SeqCst), 6);
        assert_eq!(idx.embedding_count("test-concepts").unwrap(), 5);

        let hits = semantic_search(&engine, &idx, "billing", &CaptureFilter::default()).await;
        assert!(
            hits.iter().any(|h| &h.id == id),
            "{:?}",
            hits.iter().map(|h| &h.title).collect::<Vec<_>>()
        );
    }

    #[tokio::test]
    async fn reindex_keeps_current_vectors_and_prunes_the_rest() {
        let (_tmp, paths) = vault();
        let items = concept_corpus(&paths);
        let idx = BrainIndex::open(&paths.index_db).unwrap();
        idx.reindex_from_vault(&paths).unwrap();
        let (embedder, engine) = concept_engine();
        engine.backfill(&paths.index_db).await.unwrap();

        idx.reindex_from_vault(&paths).unwrap();
        assert_eq!(idx.embedding_count("test-concepts").unwrap(), 5);
        assert_eq!(engine.backfill(&paths.index_db).await.unwrap(), 0);
        assert_eq!(embedder.calls.load(Ordering::SeqCst), 5);

        let mut edited = items[0].clone();
        edited.frontmatter.intent = "new reason to keep it".into();
        save_capture_item(&paths, &edited).unwrap();
        std::fs::remove_file(paths.root.join(&items[1].rel_path)).unwrap();
        idx.reindex_from_vault(&paths).unwrap();
        assert!(idx.embedding(&items[0].frontmatter.id).unwrap().is_none());
        assert!(idx.embedding(&items[1].frontmatter.id).unwrap().is_none());
        assert!(idx.embedding(&items[2].frontmatter.id).unwrap().is_some());
        assert_eq!(idx.embedding_count("test-concepts").unwrap(), 3);
        assert_eq!(engine.backfill(&paths.index_db).await.unwrap(), 1);
        assert_eq!(idx.embedding_count("test-concepts").unwrap(), 4);
    }

    #[tokio::test]
    async fn semantic_recall_without_keyword_overlap_and_no_false_positives() {
        let (_tmp, paths) = vault();
        let items = concept_corpus(&paths);
        let idx = BrainIndex::open(&paths.index_db).unwrap();
        idx.reindex_from_vault(&paths).unwrap();
        let (_, engine) = concept_engine();
        engine.backfill(&paths.index_db).await.unwrap();
        let all = CaptureFilter::default();

        for (q, want) in [
            ("midnight landing idea", 0),
            ("keep viewers watching", 1),
            ("concurrency lock bug", 2),
        ] {
            let lex = idx.search_filtered(q, &all).unwrap();
            assert!(
                lex.is_empty(),
                "{q:?} matched lexically: {:?}",
                lex.iter().map(|h| &h.title).collect::<Vec<_>>()
            );
            let hits = semantic_search(&engine, &idx, q, &all).await;
            assert_eq!(
                hits.len(),
                1,
                "{q:?}: {:?}",
                hits.iter().map(|h| &h.title).collect::<Vec<_>>()
            );
            assert_eq!(hits[0].id, items[want].frontmatter.id, "{q:?}");
            assert!(!hits[0].snippet.is_empty());
        }

        for q in ["quokka", "narwhal", "zxqv"] {
            assert!(
                semantic_search(&engine, &idx, q, &all).await.is_empty(),
                "{q:?}"
            );
        }

        let v = engine.query_vector("midnight landing idea").await.unwrap();
        let other = SemanticQuery {
            model: "other-model",
            ..engine.semantic_query(&v)
        };
        assert!(
            idx.search_hybrid("midnight landing idea", &all, Some(other))
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn fusion_ranks_lexical_plus_semantic_above_either_alone() {
        let (_tmp, paths) = vault();
        let lex_only = cap(
            &paths,
            "Zephyr zephyr checklist",
            "zephyr",
            "zephyr notes",
            "inbox",
            &[],
        );
        let both = cap(
            &paths,
            "Release plan",
            "ship it",
            "mentions zephyr once",
            "inbox",
            &[],
        );
        let sem_only = cap(
            &paths,
            "Launch runbook",
            "ship it",
            "rollout steps",
            "inbox",
            &[],
        );
        let idx = BrainIndex::open(&paths.index_db).unwrap();
        idx.reindex_from_vault(&paths).unwrap();
        for (item, v) in [
            (&lex_only, [0.0, 0.0, 1.0]),
            (&both, [1.0, 0.0, 0.0]),
            (&sem_only, [0.9, 0.43589, 0.0]),
        ] {
            let job = idx
                .embedding_job(&item.frontmatter.id, "hand")
                .unwrap()
                .unwrap();
            assert!(
                idx.upsert_embedding(&item.frontmatter.id, "hand", &job.content_hash, &v)
                    .unwrap()
            );
        }
        let all = CaptureFilter::default();
        let lexical: Vec<String> = idx
            .search_filtered("zephyr", &all)
            .unwrap()
            .into_iter()
            .map(|h| h.id)
            .collect();
        assert_eq!(
            lexical,
            vec![lex_only.frontmatter.id.clone(), both.frontmatter.id.clone()]
        );

        let q = [1.0f32, 0.0, 0.0];
        let sq = SemanticQuery {
            model: "hand",
            vector: &q,
            floor: 0.35,
            margin: 0.12,
        };
        let fused: Vec<String> = idx
            .search_hybrid("zephyr", &all, Some(sq))
            .unwrap()
            .into_iter()
            .map(|h| h.id)
            .collect();
        assert_eq!(
            fused,
            vec![
                both.frontmatter.id.clone(),
                lex_only.frontmatter.id.clone(),
                sem_only.frontmatter.id.clone()
            ]
        );
    }

    #[tokio::test]
    async fn symbol_terms_outrank_semantic_lookalikes() {
        let (_tmp, paths) = vault();
        let spec = cap(
            &paths,
            "Specs for agents",
            "watch later",
            "write the design down first, then check it in TLA+ before the agent codes",
            "inbox",
            &[],
        );
        let lookalike = cap(
            &paths,
            "Agent tool servers",
            "agents",
            "coding agents call tools over a model protocol",
            "inbox",
            &[],
        );
        let idx = BrainIndex::open(&paths.index_db).unwrap();
        idx.reindex_from_vault(&paths).unwrap();
        for (item, v) in [(&spec, [0.2, 0.98, 0.0]), (&lookalike, [1.0, 0.0, 0.0])] {
            let job = idx
                .embedding_job(&item.frontmatter.id, "hand")
                .unwrap()
                .unwrap();
            assert!(
                idx.upsert_embedding(&item.frontmatter.id, "hand", &job.content_hash, &v)
                    .unwrap()
            );
        }
        let q = [1.0f32, 0.0, 0.0];
        let search = |query: &str| -> Vec<String> {
            let sq = SemanticQuery {
                model: "hand",
                vector: &q,
                floor: 0.1,
                margin: 0.3,
            };
            idx.search_hybrid(query, &CaptureFilter::default(), Some(sq))
                .unwrap()
                .into_iter()
                .map(|h| h.id)
                .collect()
        };
        assert_eq!(
            search("tla+ coding agents")[0],
            spec.frontmatter.id,
            "the capture that names TLA+ comes first"
        );
        assert_eq!(
            search("coding agents")[0],
            lookalike.frontmatter.id,
            "without a symbol term the semantic match still counts"
        );
    }

    #[tokio::test]
    async fn filters_apply_to_semantic_candidates() {
        let (_tmp, paths) = vault();
        let items = concept_corpus(&paths);
        let idx = BrainIndex::open(&paths.index_db).unwrap();
        idx.reindex_from_vault(&paths).unwrap();
        let (_, engine) = concept_engine();
        engine.backfill(&paths.index_db).await.unwrap();
        let q = "midnight landing idea";
        let target = &items[0].frontmatter.id;

        let in_space = |space: &str| CaptureFilter {
            space: Some(space.into()),
            ..Default::default()
        };
        assert_eq!(
            semantic_search(&engine, &idx, q, &in_space("building")).await[0].id,
            *target
        );
        assert!(
            semantic_search(&engine, &idx, q, &in_space("video-editing"))
                .await
                .is_empty()
        );
        let typed = |t: &str| CaptureFilter {
            capture_type: Some(t.into()),
            ..Default::default()
        };
        assert_eq!(
            semantic_search(&engine, &idx, q, &typed("note"))
                .await
                .len(),
            1
        );
        assert!(
            semantic_search(&engine, &idx, q, &typed("video"))
                .await
                .is_empty()
        );
        let pinned = CaptureFilter {
            pinned_only: true,
            ..Default::default()
        };
        assert!(semantic_search(&engine, &idx, q, &pinned).await.is_empty());

        let mut item = items[0].clone();
        item.frontmatter.pinned = true;
        idx.upsert_capture(&item).unwrap();
        assert_eq!(
            semantic_search(&engine, &idx, q, &pinned).await[0].id,
            *target
        );

        item.frontmatter.status = "archived".into();
        idx.upsert_capture(&item).unwrap();
        assert!(
            semantic_search(&engine, &idx, q, &CaptureFilter::default())
                .await
                .is_empty()
        );
        let archived = CaptureFilter {
            include_archived: true,
            ..Default::default()
        };
        assert_eq!(
            semantic_search(&engine, &idx, q, &archived).await[0].id,
            *target
        );
    }

    #[tokio::test]
    async fn semantic_beats_spurious_substring_and_url_fallback_still_works() {
        let (_tmp, paths) = vault();
        let semantic_hit = cap(
            &paths,
            "Retention Pacing",
            "viewers",
            "fast cuts and retention",
            "inbox",
            &[],
        );
        let substring_only = cap(
            &paths,
            "Sourdough Bookmark",
            "baking",
            "https://example.com/archive9921xyz/file",
            "inbox",
            &[],
        );
        let idx = BrainIndex::open(&paths.index_db).unwrap();
        idx.reindex_from_vault(&paths).unwrap();
        let (_, engine) = concept_engine();
        engine.backfill(&paths.index_db).await.unwrap();

        let inf_blob = vector_to_blob(&vec![f32::INFINITY; engine.embedder().dim()]);
        idx.conn
            .execute(
                "UPDATE capture_embeddings SET embedding = ?1 WHERE capture_id = ?2",
                params![inf_blob, substring_only.frontmatter.id],
            )
            .unwrap();
        let hits = semantic_search(&engine, &idx, "hook", &CaptureFilter::default()).await;
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].id, semantic_hit.frontmatter.id);

        let valid_v = engine
            .embedder()
            .embed("baking Sourdough Bookmark")
            .await
            .unwrap();
        let job = idx
            .embedding_job(&substring_only.frontmatter.id, "other")
            .unwrap()
            .unwrap();
        idx.upsert_embedding(
            &substring_only.frontmatter.id,
            engine.model_id(),
            &job.content_hash,
            &valid_v,
        )
        .unwrap();

        let url_hits = semantic_search(&engine, &idx, "9921", &CaptureFilter::default()).await;
        assert_eq!(url_hits.len(), 1);
        assert_eq!(url_hits[0].id, substring_only.frontmatter.id);
        assert!((url_hits[0].score - 0.5).abs() < 1e-6);

        let spurious = cap(
            &paths,
            "Certificate",
            "ssl",
            "SSL certificate renewal checklist",
            "inbox",
            &[],
        );
        let feline = cap(
            &paths,
            "Feline Care",
            "pets",
            "kitten nutrition and vet visits",
            "inbox",
            &[],
        );
        idx.upsert_capture(&spurious).unwrap();
        idx.upsert_capture(&feline).unwrap();
        let sp_job = idx
            .embedding_job(&spurious.frontmatter.id, "hand")
            .unwrap()
            .unwrap();
        let fe_job = idx
            .embedding_job(&feline.frontmatter.id, "hand")
            .unwrap()
            .unwrap();
        idx.upsert_embedding(
            &spurious.frontmatter.id,
            "hand",
            &sp_job.content_hash,
            &[0.0, 1.0],
        )
        .unwrap();
        idx.upsert_embedding(
            &feline.frontmatter.id,
            "hand",
            &fe_job.content_hash,
            &[1.0, 0.0],
        )
        .unwrap();

        let sq = SemanticQuery {
            model: "hand",
            vector: &[1.0, 0.0],
            floor: 0.35,
            margin: 0.12,
        };
        let hits = idx
            .search_hybrid("cat", &CaptureFilter::default(), Some(sq))
            .unwrap();
        assert_eq!(
            hits.len(),
            1,
            "pure semantic must suppress spurious substring: {hits:?}"
        );
        assert_eq!(hits[0].id, feline.frontmatter.id);
    }

    fn grouped(
        paths: &VaultPaths,
        title: &str,
        space: &str,
        group: Option<&str>,
        media: Option<&str>,
        links: Vec<CaptureLink>,
    ) -> CaptureItem {
        write_capture(
            paths,
            &CaptureRequest {
                content: format!("{title} body"),
                intent: format!("{title} intent"),
                title: Some(title.into()),
                group: group.map(str::to_string),
                media_category: media.map(str::to_string),
                links,
                ..Default::default()
            },
            space.into(),
            vec![],
            0.9,
        )
        .unwrap()
    }

    fn to(target: &str, kind: LinkTargetKind, source: LinkSource) -> CaptureLink {
        CaptureLink {
            target: target.into(),
            target_kind: kind,
            reason: Some("why".into()),
            source,
            weight: 1.0,
        }
    }

    fn hand_embed(idx: &BrainIndex, id: &str, v: &[f32]) {
        let job = idx.embedding_job(id, "hand").unwrap().unwrap();
        assert!(
            idx.upsert_embedding(id, "hand", &job.content_hash, v)
                .unwrap()
        );
    }

    fn search_ids(idx: &BrainIndex, query: &str) -> Vec<String> {
        idx.search(query, None, None, 10)
            .unwrap()
            .into_iter()
            .map(|h| h.id)
            .collect()
    }

    #[test]
    fn reindex_keeps_rows_and_history_of_malformed_files_and_prunes_genuine_deletions() {
        let (_tmp, paths) = vault();
        let a = cap(
            &paths,
            "Quokka pricing page",
            "pricing",
            "quokka body",
            "inbox",
            &[],
        );
        let b = cap(
            &paths,
            "Wombat landing",
            "landing",
            "wombat body",
            "inbox",
            &[],
        );
        let c = cap(&paths, "Numbat notes", "notes", "numbat body", "inbox", &[]);
        let (a_id, b_id, c_id) = (&a.frontmatter.id, &b.frontmatter.id, &c.frontmatter.id);
        let idx = BrainIndex::open(&paths.index_db).unwrap();
        assert!(idx.reindex_from_vault(&paths).unwrap().is_clean());
        let job = idx.embedding_job(a_id, "m").unwrap().unwrap();
        assert!(
            idx.upsert_embedding(a_id, "m", &job.content_hash, &[1.0, 0.0])
                .unwrap()
        );
        assert!(idx.record_access(a_id, true, Some("mcp")).unwrap());
        assert!(idx.record_access(c_id, false, None).unwrap());

        let a_path = paths.root.join(&a.rel_path);
        let a_raw = std::fs::read_to_string(&a_path).unwrap();
        std::fs::write(&a_path, "---\nid: [unterminated\n").unwrap();
        std::fs::remove_file(paths.root.join(&c.rel_path)).unwrap();

        let report = idx.reindex_from_vault(&paths).unwrap();
        assert_eq!(report.indexed, 1);
        assert_eq!(report.preserved, vec![a_id.clone()]);
        assert_eq!(report.removed, vec![c_id.clone()]);
        assert_eq!(report.issues.len(), 1);
        assert_eq!(
            report.issues[0].kind,
            thatthing_core::CaptureScanIssueKind::Malformed
        );
        assert_eq!(report.issues[0].rel_path, a.rel_path);
        assert!(report.warnings().iter().any(|w| w.contains(&a.rel_path)));
        assert!(
            report
                .warnings()
                .iter()
                .any(|w| w.contains("thing reindex"))
        );

        assert_eq!(search_ids(&idx, "quokka"), vec![a_id.clone()]);
        assert_eq!(search_ids(&idx, "wombat"), vec![b_id.clone()]);
        assert!(!search_ids(&idx, "numbat").contains(c_id));
        let count: i64 = idx
            .conn
            .query_row(
                "SELECT count(*) FROM captures_fts WHERE captures_fts MATCH 'numbat'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 0);
        assert_eq!(idx.activity(a_id).unwrap(), (1, 1));
        assert!(idx.embedding(a_id).unwrap().is_some());
        assert_eq!(idx.activity(c_id).unwrap(), (0, 0));
        assert!(idx.rel_path_for_id(c_id).unwrap().is_none());

        std::fs::write(&a_path, a_raw.replace("quokka body", "quokka repaired")).unwrap();
        let report = idx.reindex_from_vault(&paths).unwrap();
        assert!(report.is_clean(), "{:?}", report.warnings());
        assert_eq!(report.indexed, 2);
        assert!(report.removed.is_empty());
        assert_eq!(search_ids(&idx, "repaired"), vec![a_id.clone()]);
        assert_eq!(idx.activity(a_id).unwrap(), (1, 1));

        std::fs::remove_file(&a_path).unwrap();
        let report = idx.reindex_from_vault(&paths).unwrap();
        assert_eq!(report.removed, vec![a_id.clone()]);
        assert!(search_ids(&idx, "quokka").is_empty());
        assert_eq!(idx.activity(a_id).unwrap(), (0, 0));
        assert!(idx.embedding(a_id).unwrap().is_none());
    }

    #[test]
    fn reindex_keeps_everything_when_captures_dir_is_missing() {
        let (_tmp, paths) = vault();
        let a = cap(
            &paths,
            "Quokka pricing page",
            "pricing",
            "quokka body",
            "inbox",
            &[],
        );
        let idx = BrainIndex::open(&paths.index_db).unwrap();
        idx.reindex_from_vault(&paths).unwrap();
        let moved = paths.root.join("captures-away");
        std::fs::rename(&paths.captures_dir, &moved).unwrap();

        let report = idx.reindex_from_vault(&paths).unwrap();
        assert_eq!(report.preserved, vec![a.frontmatter.id.clone()]);
        assert!(report.removed.is_empty());
        assert_eq!(
            report.issues[0].kind,
            thatthing_core::CaptureScanIssueKind::Walk
        );
        assert_eq!(search_ids(&idx, "quokka"), vec![a.frontmatter.id.clone()]);

        std::fs::rename(&moved, &paths.captures_dir).unwrap();
        assert!(idx.reindex_from_vault(&paths).unwrap().is_clean());
    }

    #[cfg(unix)]
    #[test]
    fn reindex_keeps_rows_under_unreadable_directories() {
        use std::os::unix::fs::PermissionsExt;
        let (_tmp, paths) = vault();
        let a = cap(
            &paths,
            "Quokka pricing page",
            "pricing",
            "quokka body",
            "inbox",
            &[],
        );
        let b = cap(
            &paths,
            "Wombat landing",
            "landing",
            "wombat body",
            "inbox",
            &[],
        );
        let nested = paths.captures_dir.join("nested");
        std::fs::create_dir(&nested).unwrap();
        let file_name = a.rel_path.rsplit('/').next().unwrap();
        std::fs::rename(paths.root.join(&a.rel_path), nested.join(file_name)).unwrap();
        let idx = BrainIndex::open(&paths.index_db).unwrap();
        assert!(idx.reindex_from_vault(&paths).unwrap().is_clean());
        assert_eq!(
            idx.rel_path_for_id(&a.frontmatter.id).unwrap().as_deref(),
            Some(format!("captures/nested/{file_name}").as_str())
        );

        std::fs::set_permissions(&nested, std::fs::Permissions::from_mode(0o000)).unwrap();
        let listable = std::fs::read_dir(&nested).is_ok();
        let report = idx.reindex_from_vault(&paths);
        std::fs::set_permissions(&nested, std::fs::Permissions::from_mode(0o755)).unwrap();
        if listable {
            return;
        }
        let report = report.unwrap();
        assert_eq!(report.preserved, vec![a.frontmatter.id.clone()]);
        assert!(report.removed.is_empty());
        assert_eq!(
            report.issues[0].kind,
            thatthing_core::CaptureScanIssueKind::Walk
        );
        assert_eq!(report.issues[0].rel_path, "captures/nested");
        assert_eq!(search_ids(&idx, "quokka"), vec![a.frontmatter.id.clone()]);
        assert_eq!(search_ids(&idx, "wombat"), vec![b.frontmatter.id.clone()]);

        assert!(idx.reindex_from_vault(&paths).unwrap().is_clean());
    }

    #[test]
    fn reindex_keeps_the_indexed_file_when_ids_collide() {
        let (_tmp, paths) = vault();
        let a = cap(
            &paths,
            "Quokka pricing page",
            "pricing",
            "quokka body",
            "inbox",
            &[],
        );
        let id = a.frontmatter.id.clone();
        let raw = std::fs::read_to_string(paths.root.join(&a.rel_path)).unwrap();
        std::fs::rename(
            paths.root.join(&a.rel_path),
            paths.captures_dir.join("zz-moved.md"),
        )
        .unwrap();
        let idx = BrainIndex::open(&paths.index_db).unwrap();
        assert!(idx.reindex_from_vault(&paths).unwrap().is_clean());

        let copy = paths.captures_dir.join(format!("{id}-copy.md"));
        std::fs::write(&copy, raw.replace("quokka body", "stale copy body")).unwrap();
        let report = idx.reindex_from_vault(&paths).unwrap();
        assert_eq!(report.indexed, 1);
        assert!(report.removed.is_empty() && report.preserved.is_empty());
        assert_eq!(report.issues.len(), 1);
        let issue = &report.issues[0];
        assert_eq!(
            issue.kind,
            thatthing_core::CaptureScanIssueKind::DuplicateId
        );
        assert_eq!(issue.rel_path, format!("captures/{id}-copy.md"));
        assert!(issue.message.contains("captures/zz-moved.md"));
        assert_eq!(
            idx.rel_path_for_id(&id).unwrap().as_deref(),
            Some("captures/zz-moved.md")
        );
        assert_eq!(search_ids(&idx, "quokka"), vec![id.clone()]);
        assert!(search_ids(&idx, "stale").is_empty());

        std::fs::remove_file(paths.captures_dir.join("zz-moved.md")).unwrap();
        let report = idx.reindex_from_vault(&paths).unwrap();
        assert!(report.is_clean());
        assert_eq!(
            idx.rel_path_for_id(&id).unwrap().as_deref(),
            Some(format!("captures/{id}-copy.md").as_str())
        );
        assert_eq!(search_ids(&idx, "stale"), vec![id]);
    }

    #[test]
    fn links_and_activity_follow_upserts_reindex_and_deletes() {
        let (_tmp, paths) = vault();
        let b = grouped(&paths, "Pricing grid", "building", None, None, vec![]);
        let c = grouped(
            &paths,
            "Color grade",
            "video-editing",
            Some("color"),
            None,
            vec![],
        );
        let a = grouped(
            &paths,
            "Cold open hook",
            "video-editing",
            Some("storytelling/hooks"),
            Some("tweet"),
            vec![
                to(&b.frontmatter.id, LinkTargetKind::Capture, LinkSource::User),
                to("building", LinkTargetKind::Space, LinkSource::Agent),
            ],
        );
        let idx = BrainIndex::open(&paths.index_db).unwrap();
        idx.reindex_from_vault(&paths).unwrap();
        let (a_id, b_id, c_id) = (&a.frontmatter.id, &b.frontmatter.id, &c.frontmatter.id);

        let out = idx.links_for_capture(a_id).unwrap();
        assert_eq!(out.len(), 2);
        assert_eq!(
            (out[0].target.as_str(), out[0].source),
            (b_id.as_str(), LinkSource::User)
        );
        assert_eq!(
            (out[1].target.as_str(), out[1].target_kind),
            ("building", LinkTargetKind::Space)
        );
        let incoming = idx.links_for_capture(b_id).unwrap();
        assert_eq!(
            incoming,
            vec![CaptureLink {
                target: a_id.clone(),
                ..to("", LinkTargetKind::Capture, LinkSource::User)
            }]
        );
        let hit = |id: &str| {
            idx.list_filtered(&CaptureFilter::default())
                .unwrap()
                .into_iter()
                .find(|h| h.id == id)
                .unwrap()
        };
        assert_eq!(hit(a_id).link_count, Some(2));
        assert_eq!(hit(b_id).link_count, Some(1));
        assert_eq!(hit(a_id).group.as_deref(), Some("storytelling/hooks"));
        assert_eq!(hit(a_id).media_category.as_deref(), Some("tweet"));

        assert!(idx.record_access(a_id, false, None).unwrap());
        assert!(idx.record_access(a_id, true, Some("mcp")).unwrap());
        assert!(!idx.record_access("NOPE", true, Some("mcp")).unwrap());
        assert_eq!(idx.activity(a_id).unwrap(), (2, 1));
        assert_eq!(hit(a_id).access_count, Some(2));
        let last_agent: Option<String> = idx
            .conn
            .query_row(
                "SELECT last_agent FROM capture_activity WHERE capture_id = ?1",
                params![a_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(last_agent.as_deref(), Some("mcp"));
        assert_eq!(
            (hit(a_id).agent_reads, hit(a_id).last_agent.as_deref()),
            (Some(1), Some("mcp"))
        );
        assert!(hit(b_id).agent_reads.is_none() && hit(b_id).last_agent.is_none());
        assert!(idx.record_access(c_id, false, None).unwrap());
        let all = idx.list_activity(None, None, 50).unwrap();
        assert_eq!(all.len(), 2);
        let one = idx.list_activity(Some(a_id), None, 50).unwrap();
        assert_eq!(one.len(), 1);
        assert_eq!(
            (
                one[0].access_count,
                one[0].agent_reads,
                one[0].last_agent.as_deref()
            ),
            (2, 1, Some("mcp"))
        );
        assert!(one[0].last_accessed_at.is_some());
        let by_agent = idx.list_activity(None, Some("MCP"), 50).unwrap();
        assert_eq!(
            by_agent
                .iter()
                .map(|r| r.capture_id.as_str())
                .collect::<Vec<_>>(),
            vec![a_id.as_str()]
        );
        assert!(
            idx.list_activity(None, Some("cursor"), 50)
                .unwrap()
                .is_empty()
        );
        assert_eq!(idx.list_activity(None, None, 1).unwrap().len(), 1);
        assert!(
            !std::fs::read_to_string(paths.root.join(&a.rel_path))
                .unwrap()
                .contains("access")
        );

        idx.conn.execute("DELETE FROM capture_links", []).unwrap();
        assert!(idx.links_for_capture(a_id).unwrap().is_empty());
        std::fs::remove_file(paths.root.join(&c.rel_path)).unwrap();
        idx.reindex_from_vault(&paths).unwrap();
        assert_eq!(idx.links_for_capture(a_id).unwrap().len(), 2);
        assert_eq!(idx.activity(a_id).unwrap(), (2, 1));
        assert_eq!(
            idx.activity(c_id).unwrap(),
            (0, 0),
            "activity of a capture gone from disk is pruned"
        );
        assert_eq!(idx.list_activity(None, None, 50).unwrap().len(), 1);

        idx.delete_capture(b_id).unwrap();
        assert_eq!(idx.links_for_capture(a_id).unwrap().len(), 1);
        idx.delete_capture(a_id).unwrap();
        let rows: i64 = idx
            .conn
            .query_row("SELECT COUNT(*) FROM capture_links", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, 0);
        assert!(idx.list_activity(None, None, 50).unwrap().is_empty());

        let mut selfish = grouped(&paths, "Loop", "inbox", None, None, vec![]);
        selfish.frontmatter.links.push(to(
            &selfish.frontmatter.id,
            LinkTargetKind::Capture,
            LinkSource::User,
        ));
        idx.upsert_capture(&selfish).unwrap();
        assert!(
            idx.links_for_capture(&selfish.frontmatter.id)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn group_prefix_and_media_category_filter_and_search() {
        let (_tmp, paths) = vault();
        let hooks = grouped(
            &paths,
            "Hook list",
            "video-editing",
            Some("storytelling/hooks"),
            Some("tweet"),
            vec![],
        );
        let story = grouped(
            &paths,
            "Story arcs",
            "video-editing",
            Some("storytelling"),
            Some("diagram"),
            vec![],
        );
        let other = grouped(
            &paths,
            "Story tellingness",
            "video-editing",
            Some("storytelling-extra"),
            None,
            vec![],
        );
        let _none = grouped(
            &paths,
            "Loose",
            "video-editing",
            None,
            Some("tweet"),
            vec![],
        );
        let idx = BrainIndex::open(&paths.index_db).unwrap();
        idx.reindex_from_vault(&paths).unwrap();
        let ids = |f: CaptureFilter| -> Vec<String> {
            let mut v: Vec<String> = idx
                .list_filtered(&f)
                .unwrap()
                .into_iter()
                .map(|h| h.id)
                .collect();
            v.sort();
            v
        };
        let mut want = vec![hooks.frontmatter.id.clone(), story.frontmatter.id.clone()];
        want.sort();
        assert_eq!(
            ids(CaptureFilter {
                group_prefix: Some("Storytelling".into()),
                ..Default::default()
            }),
            want
        );
        assert_eq!(
            ids(CaptureFilter {
                group_prefix: Some("storytelling/hooks".into()),
                ..Default::default()
            }),
            vec![hooks.frontmatter.id.clone()]
        );
        assert_eq!(
            ids(CaptureFilter {
                group_prefix: Some("storytelling-extra".into()),
                ..Default::default()
            }),
            vec![other.frontmatter.id.clone()]
        );
        assert!(
            ids(CaptureFilter {
                group_prefix: Some("../x".into()),
                ..Default::default()
            })
            .is_empty()
        );
        assert_eq!(
            ids(CaptureFilter {
                media_category: Some("TWEET".into()),
                ..Default::default()
            })
            .len(),
            2
        );
        assert_eq!(
            ids(CaptureFilter {
                group_prefix: Some("storytelling".into()),
                media_category: Some("tweet".into()),
                ..Default::default()
            }),
            vec![hooks.frontmatter.id.clone()]
        );
        let filter = CaptureFilter {
            group_prefix: Some("storytelling".into()),
            ..Default::default()
        };
        assert_eq!(
            idx.search_filtered("diagram", &filter).unwrap()[0].id,
            story.frontmatter.id
        );
        assert_eq!(
            idx.search("hooks", None, None, 5).unwrap()[0].id,
            hooks.frontmatter.id
        );
    }

    /// Mean-pooled embeddings share one big direction, so these hand vectors do too: every pair
    /// has a raw cosine above 0.85, and only the topic axes tell captures apart.
    fn topical(topic: usize, other: (usize, f32), jitter: f32) -> Vec<f32> {
        let mut v = vec![0.0f32; 10];
        v[0] = 3.0;
        v[1 + topic] = 1.0;
        v[1 + other.0] += other.1;
        v[9] = jitter;
        crate::embed::l2_normalize(&mut v);
        v
    }

    #[test]
    fn related_captures_and_auto_link_candidates_from_vectors() {
        let (_tmp, paths) = vault();
        let x = grouped(
            &paths,
            "Retention hook",
            "video-editing",
            None,
            None,
            vec![],
        );
        let y = grouped(&paths, "Onboarding hook", "building", None, None, vec![]);
        let z = grouped(&paths, "Jump cuts", "video-editing", None, None, vec![]);
        let w = grouped(&paths, "Sourdough", "personal", None, None, vec![]);
        let near = grouped(&paths, "Barely cross", "agency", None, None, vec![]);
        let fillers: Vec<CaptureItem> = ["Taxes", "Running", "Lisbon", "Ceramics"]
            .into_iter()
            .map(|t| grouped(&paths, t, "personal", None, None, vec![]))
            .collect();
        let idx = BrainIndex::open(&paths.index_db).unwrap();
        idx.reindex_from_vault(&paths).unwrap();
        let id = |c: &CaptureItem| c.frontmatter.id.clone();
        hand_embed(&idx, &id(&x), &topical(0, (0, 0.0), 0.1));
        hand_embed(&idx, &id(&y), &topical(0, (1, 0.3), 0.0));
        hand_embed(&idx, &id(&z), &topical(0, (0, 0.0), -0.1));
        hand_embed(&idx, &id(&w), &topical(2, (2, 0.0), 0.0));
        hand_embed(&idx, &id(&near), &topical(1, (0, 0.4), 0.0));
        for (i, f) in fillers.iter().enumerate() {
            hand_embed(&idx, &id(f), &topical(3 + i, (3 + i, 0.0), 0.0));
        }
        let raw = |a: &[f32], b: &[f32]| a.iter().zip(b).map(|(x, y)| x * y).sum::<f32>();
        assert!(raw(&topical(0, (0, 0.0), 0.1), &topical(2, (2, 0.0), 0.0)) > 0.85);

        let auto = idx.auto_link_candidates(&id(&x), "hand", 0.3, 4).unwrap();
        let mut targets: Vec<&str> = auto.iter().map(|l| l.target.as_str()).collect();
        targets.sort();
        let mut expected = vec![id(&y), id(&z)];
        expected.sort();
        assert_eq!(
            targets, expected,
            "only the two captures on the same topic link"
        );
        assert!(
            auto.iter()
                .all(|l| l.source == LinkSource::Auto && l.target_kind == LinkTargetKind::Capture)
        );
        let reason = |target: &str| {
            auto.iter()
                .find(|l| l.target == target)
                .and_then(|l| l.reason.clone())
        };
        assert_eq!(reason(&id(&y)).as_deref(), Some("similar idea in building"));
        assert_eq!(reason(&id(&z)).as_deref(), Some("similar capture"));
        assert_eq!(
            idx.auto_link_candidates(&id(&x), "hand", 0.3, 1)
                .unwrap()
                .len(),
            1
        );
        assert!(
            idx.auto_link_candidates(&id(&x), "hand", 0.99, 4)
                .unwrap()
                .is_empty(),
            "the model or user minimum still applies"
        );
        assert!(
            idx.auto_link_candidates(&id(&w), "hand", 0.3, 4)
                .unwrap()
                .is_empty(),
            "an unrelated capture links to nothing"
        );
        assert!(
            idx.auto_link_candidates(&id(&x), "other-model", 0.3, 4)
                .unwrap()
                .is_empty()
        );
        assert!(
            idx.auto_link_candidates("NOPE", "hand", 0.3, 4)
                .unwrap()
                .is_empty()
        );

        let mut xi = x.clone();
        xi.frontmatter
            .links
            .push(to(&id(&w), LinkTargetKind::Capture, LinkSource::User));
        idx.upsert_capture(&xi).unwrap();
        let related = idx
            .related_captures(&id(&x), Some("hand"), 0.15, 8)
            .unwrap();
        let order: Vec<&str> = related.iter().map(|r| r.hit.id.as_str()).collect();
        assert_eq!(order[0], id(&w), "explicit links come first");
        assert!(related[0].explicit_link.is_some());
        assert!(order.contains(&id(&y).as_str()) && order.contains(&id(&z).as_str()));
        assert!(
            fillers.iter().all(|f| !order.contains(&id(f).as_str())),
            "unrelated captures are not related just because raw cosines are high: {order:?}"
        );
        assert_eq!(
            idx.related_captures(&id(&w), None, 0.15, 8).unwrap()[0]
                .hit
                .id,
            id(&x)
        );
        let mut yi = y.clone();
        yi.frontmatter
            .links
            .push(to(&id(&x), LinkTargetKind::Capture, LinkSource::Agent));
        idx.upsert_capture(&yi).unwrap();
        let auto: Vec<String> = idx
            .auto_link_candidates(&id(&x), "hand", 0.3, 4)
            .unwrap()
            .into_iter()
            .map(|l| l.target)
            .collect();
        assert_eq!(auto, vec![id(&z)]);

        let explicit = idx.related_captures(&id(&x), None, 0.15, 8).unwrap();
        assert_eq!(
            explicit
                .iter()
                .map(|r| r.hit.id.clone())
                .collect::<Vec<_>>(),
            vec![id(&w), id(&y)]
        );
        let mut zi = z.clone();
        zi.frontmatter.status = "archived".into();
        idx.upsert_capture(&zi).unwrap();
        let related = idx
            .related_captures(&id(&x), Some("hand"), 0.15, 8)
            .unwrap();
        assert!(related.iter().all(|r| r.hit.id != id(&z)));
    }

    #[test]
    fn auto_links_merge_into_markdown_without_touching_user_links() {
        let (_tmp, paths) = vault();
        let x = grouped(
            &paths,
            "Retention hook",
            "video-editing",
            None,
            None,
            vec![],
        );
        let y = grouped(&paths, "Onboarding hook", "building", None, None, vec![]);
        let z = grouped(&paths, "Jump cuts", "video-editing", None, None, vec![]);
        let idx = BrainIndex::open(&paths.index_db).unwrap();
        idx.reindex_from_vault(&paths).unwrap();
        let (xi, yi, zi) = (
            x.frontmatter.id.clone(),
            y.frontmatter.id.clone(),
            z.frontmatter.id.clone(),
        );
        hand_embed(&idx, &xi, &[1.0, 0.0]);
        hand_embed(&idx, &yi, &[0.98, 0.198_99]);
        hand_embed(&idx, &zi, &[0.9, 0.435_89]);
        crate::link_capture(
            &paths,
            &idx,
            &xi,
            CaptureLink {
                weight: 0.4,
                ..to(&zi, LinkTargetKind::Capture, LinkSource::User)
            },
        )
        .unwrap()
        .unwrap();

        let updated = crate::apply_auto_links(&paths, &idx, &xi, "hand", 0.5)
            .unwrap()
            .unwrap();
        let links = &updated.frontmatter.links;
        assert_eq!(links.len(), 2);
        assert_eq!(
            (links[0].target.as_str(), links[0].source, links[0].weight),
            (zi.as_str(), LinkSource::User, 0.4)
        );
        assert_eq!(
            (links[1].target.as_str(), links[1].source),
            (yi.as_str(), LinkSource::Auto)
        );
        assert!(idx.embedding_job(&xi, "hand").unwrap().is_none());
        assert!(
            crate::apply_auto_links(&paths, &idx, &xi, "hand", 0.5)
                .unwrap()
                .is_none()
        );
        let on_disk = thatthing_core::read_capture_by_id(&paths, &xi)
            .unwrap()
            .unwrap();
        assert_eq!(on_disk.frontmatter.links, updated.frontmatter.links);

        let (_, changed) = crate::unlink_capture(&paths, &idx, &yi, &xi, None)
            .unwrap()
            .unwrap();
        assert_eq!(changed, vec![xi.clone()]);
        assert!(idx.links_for_capture(&yi).unwrap().is_empty());
        let (_, changed) = crate::unlink_capture(&paths, &idx, &yi, &xi, None)
            .unwrap()
            .unwrap();
        assert!(changed.is_empty());
        assert!(
            crate::resolve_link_target(
                &idx,
                &xi,
                to(&xi, LinkTargetKind::Capture, LinkSource::User)
            )
            .is_err()
        );
        assert!(
            crate::resolve_link_target(
                &idx,
                &xi,
                to("NOPE", LinkTargetKind::Capture, LinkSource::User)
            )
            .is_err()
        );
        let prefix = &yi[..yi.len() - 2];
        assert_eq!(
            crate::resolve_link_target(
                &idx,
                &xi,
                to(prefix, LinkTargetKind::Capture, LinkSource::User)
            )
            .unwrap()
            .target,
            yi
        );
    }

    #[test]
    fn brain_graph_from_index_grows_with_access() {
        let (_tmp, paths) = vault();
        let b = grouped(&paths, "Pricing grid", "building", None, None, vec![]);
        let a = grouped(
            &paths,
            "Cold open",
            "video-editing",
            Some("storytelling/hooks"),
            None,
            vec![to(
                &b.frontmatter.id,
                LinkTargetKind::Capture,
                LinkSource::User,
            )],
        );
        let mut gone = grouped(&paths, "Archived", "video-editing", None, None, vec![]);
        gone.frontmatter.status = "archived".into();
        thatthing_core::save_capture_item(&paths, &gone).unwrap();
        let idx = BrainIndex::open(&paths.index_db).unwrap();
        idx.reindex_from_vault(&paths).unwrap();
        let spaces = thatthing_core::default_spaces();
        let opts = crate::BrainGraphOptions::default();
        let graph = |root: &str| {
            idx.brain_graph(&spaces, &crate::BrainRoot::parse(root).unwrap(), &opts)
                .unwrap()
        };

        let before = graph("brain").unwrap();
        assert_eq!(before.total_captures, 2);
        assert_eq!(before.total_links, 1);
        let maturity = |g: &thatthing_protocol::BrainGraph, id: &str| {
            g.nodes.iter().find(|n| n.id == id).unwrap().maturity
        };
        idx.record_access(&a.frontmatter.id, true, Some("mcp"))
            .unwrap();
        let after = graph("brain").unwrap();
        assert!(maturity(&after, &a.frontmatter.id) > maturity(&before, &a.frontmatter.id));
        assert_eq!(
            after
                .nodes
                .iter()
                .find(|n| n.id == a.frontmatter.id)
                .unwrap()
                .agent_reads,
            1
        );
        assert_eq!(graph("brain").unwrap(), after);

        let space = graph("space:video-editing").unwrap();
        assert_eq!(space.nodes.len(), 1);
        assert_eq!(space.nodes[0].id, "group:video-editing/storytelling");
        assert_eq!(space.cross_area_anchors[0].space, "building");
        let hooks = graph("group:video-editing/storytelling/hooks").unwrap();
        assert_eq!(hooks.nodes[0].id, a.frontmatter.id);
        assert!(graph("group:video-editing/nothing").is_none());
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn apple_contextual_embeddings_recall_concepts_end_to_end() {
        let started = std::time::Instant::now();
        let Some(apple) = tokio::task::spawn_blocking(crate::embed::AppleContextualEmbedder::load)
            .await
            .unwrap()
        else {
            eprintln!("skipping: NLContextualEmbedding assets unavailable on this Mac");
            return;
        };
        let load_ms = started.elapsed().as_millis();
        let engine = SemanticEngine::new(Arc::new(apple));
        assert_eq!(engine.model_id(), crate::embed::APPLE_MODEL_ID);
        assert_eq!(engine.embedder().dim(), 512);

        let (_tmp, paths) = vault();
        let items: Vec<CaptureItem> = [
            "Late night homepage copy draft for SaaS launch",
            "fast jump cut pacing and audience retention",
            "Rust async mutex deadlock debugging guide",
            "Homemade sourdough bread fermentation recipe",
        ]
        .iter()
        .map(|t| cap(&paths, t, "", t, "inbox", &[]))
        .collect();
        let idx = BrainIndex::open(&paths.index_db).unwrap();
        idx.reindex_from_vault(&paths).unwrap();
        let t = std::time::Instant::now();
        assert_eq!(engine.backfill(&paths.index_db).await.unwrap(), 4);
        let embed_ms = t.elapsed().as_secs_f64() * 1000.0 / 4.0;
        let v = idx.embedding(&items[0].frontmatter.id).unwrap().unwrap().1;
        let norm: f32 = v.iter().map(|x| x * x).sum::<f32>().sqrt();
        assert!((norm - 1.0).abs() < 1e-3);

        let all = CaptureFilter::default();
        for (q, want) in [
            ("hook viewers in first 3 seconds", 1),
            ("midnight landing page idea", 0),
            ("concurrency lock bug in backend code", 2),
        ] {
            let t = std::time::Instant::now();
            let hits = semantic_search(&engine, &idx, q, &all).await;
            eprintln!(
                "{q:?} -> {:?} in {:.1}ms",
                hits.iter().map(|h| &h.title).collect::<Vec<_>>(),
                t.elapsed().as_secs_f64() * 1000.0
            );
            assert!(!hits.is_empty(), "{q:?} found nothing");
            assert_eq!(hits[0].id, items[want].frontmatter.id, "{q:?}");
        }
        for q in ["quokka", "narwhal"] {
            let hits = semantic_search(&engine, &idx, q, &all).await;
            assert!(
                hits.is_empty(),
                "{q:?} -> {:?}",
                hits.iter().map(|h| &h.title).collect::<Vec<_>>()
            );
        }
        eprintln!("apple embedder: load {load_ms}ms, {embed_ms:.1}ms per capture");
    }

    #[test]
    fn revisits_count_distinct_older_saves_opened_this_week() {
        let (_tmp, paths) = vault();
        let idx = BrainIndex::open(&paths.index_db).unwrap();
        let mut old = cap(&paths, "Old", "", "older", "inbox", &[]);
        old.frontmatter.captured_at -= chrono::Duration::days(9);
        idx.upsert_capture(&old).unwrap();
        let new = cap(&paths, "New", "", "newer", "inbox", &[]);
        idx.upsert_capture(&new).unwrap();
        idx.record_access(&new.frontmatter.id, false, None).unwrap();
        assert_eq!(idx.revisited_count().unwrap(), 0);
        idx.record_access(&old.frontmatter.id, true, Some("codex"))
            .unwrap();
        idx.record_access(&old.frontmatter.id, false, None).unwrap();
        assert_eq!(idx.revisited_count().unwrap(), 1);
        idx.conn
            .execute(
                "UPDATE capture_activity SET last_accessed_at = ?1",
                [(Utc::now() - chrono::Duration::days(8)).to_rfc3339()],
            )
            .unwrap();
        assert_eq!(idx.revisited_count().unwrap(), 0);
    }

    #[test]
    fn activity_tracks_per_agent_read_counts_independently() {
        let (_tmp, paths) = vault();
        let a = cap(
            &paths,
            "Shared reference",
            "hooks",
            "body",
            "video-editing",
            &[],
        );
        let idx = BrainIndex::open(&paths.index_db).unwrap();
        idx.upsert_capture(&a).unwrap();

        assert!(
            idx.record_access(&a.frontmatter.id, true, Some("claude-code"))
                .unwrap()
        );
        assert!(
            idx.record_access(&a.frontmatter.id, true, Some("codex"))
                .unwrap()
        );
        assert!(
            idx.record_access(&a.frontmatter.id, true, Some("claude-code"))
                .unwrap()
        );
        assert!(idx.record_access(&a.frontmatter.id, false, None).unwrap());

        let rows = idx
            .list_activity(Some(&a.frontmatter.id), None, 10)
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].access_count, 4);
        assert_eq!(rows[0].agent_reads, 3);
        assert_eq!(rows[0].last_agent.as_deref(), Some("claude-code"));
        assert_eq!(rows[0].agent_counts.get("claude-code"), Some(&2));
        assert_eq!(rows[0].agent_counts.get("codex"), Some(&1));

        let codex_rows = idx.list_activity(None, Some("codex"), 10).unwrap();
        assert_eq!(codex_rows.len(), 1);
        assert_eq!(codex_rows[0].capture_id, a.frontmatter.id);

        idx.delete_capture(&a.frontmatter.id).unwrap();
        assert!(idx.list_activity(None, None, 10).unwrap().is_empty());
    }
}
