use crate::hybrid::{Candidate, focused_snippet, fts_match_expr, plan_query, rerank};
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use engram_core::{list_captures, normalize_url_for_dedup, VaultPaths};
use engram_protocol::{CaptureItem, CaptureType, SearchHit, SpaceCount, SpaceDef};
use rusqlite::types::Value as SqlValue;
use rusqlite::{params, params_from_iter, Connection, OptionalExtension};
use std::collections::{BTreeMap, HashSet};
use std::path::Path;

/// Filters shared by listing and search.
#[derive(Debug, Clone)]
pub struct CaptureFilter {
    pub space: Option<String>,
    pub capture_type: Option<String>,
    pub pinned_only: bool,
    pub include_archived: bool,
    pub limit: usize,
    /// List pinned captures before the rest (listing only; search ranks by relevance).
    pub pinned_first: bool,
}

impl Default for CaptureFilter {
    fn default() -> Self {
        Self {
            space: None,
            capture_type: None,
            pinned_only: false,
            include_archived: false,
            limit: 50,
            pinned_first: false,
        }
    }
}

impl CaptureFilter {
    /// Append `AND ...` clauses for this filter (columns qualified with `c.`).
    fn sql(&self, binds: &mut Vec<SqlValue>) -> String {
        let mut sql = String::new();
        if !self.include_archived {
            sql.push_str(" AND c.status != 'archived'");
        }
        if self.pinned_only {
            sql.push_str(" AND c.pinned = 1");
        }
        if let Some(sp) = self.space.as_deref().filter(|s| !s.is_empty()) {
            binds.push(SqlValue::Text(sp.to_string()));
            sql.push_str(&format!(" AND c.space = ?{}", binds.len()));
        }
        if let Some(ct) = self.capture_type.as_deref().filter(|s| !s.is_empty()) {
            binds.push(SqlValue::Text(CaptureType::parse(ct).as_str().to_string()));
            sql.push_str(&format!(" AND c.capture_type = ?{}", binds.len()));
        }
        sql
    }
}

const HIT_COLUMNS: &str = "c.id, c.capture_type, c.title, c.author, c.space, c.intent, c.tags_json, \
     c.source_url, c.captured_at, c.confidence, c.status, c.body, c.domain, c.thumbnail_url, \
     c.duration_secs, c.word_count, c.summary, c.attachment_path, c.pinned, c.enrichment_status";
/// Index of the first column after `HIT_COLUMNS`.
const EXTRA_COL: usize = 20;
const FTS_CANDIDATES: usize = 200;
const FALLBACK_SCAN_THRESHOLD: usize = 40;
const FALLBACK_SCAN_ROWS: usize = 1_500;
const SNIPPET_CHARS: usize = 180;

pub struct BrainIndex {
    conn: Connection,
}

impl BrainIndex {
    pub fn open(db_path: impl AsRef<Path>) -> Result<Self> {
        if let Some(parent) = db_path.as_ref().parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(db_path.as_ref())
            .with_context(|| format!("failed to open index db {}", db_path.as_ref().display()))?;
        // Set busy_timeout before any PRAGMA/DDL so concurrent opens wait instead of returning SQLITE_BUSY.
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        let idx = Self { conn };
        idx.init_schema()?;
        Ok(idx)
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
            "#,
        )?;

        // Forward-compatible migrations: add any column an older DB is missing.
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
        ] {
            if !existing.contains(col) {
                self.conn
                    .execute(&format!("ALTER TABLE captures ADD COLUMN {col} {decl}"), [])
                    .with_context(|| format!("failed to migrate captures.{col}"))?;
            }
        }
        self.conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_captures_normalized_url ON captures(normalized_url);
             CREATE INDEX IF NOT EXISTS idx_captures_pinned ON captures(pinned);",
        )?;

        // Backfill dedup keys for rows indexed before `normalized_url` existed.
        let missing: Vec<(String, String)> = {
            let mut stmt = self.conn.prepare(
                "SELECT id, source_url FROM captures WHERE normalized_url IS NULL AND source_url IS NOT NULL",
            )?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        for (id, url) in missing {
            self.conn.execute(
                "UPDATE captures SET normalized_url = ?1 WHERE id = ?2",
                params![normalize_url_for_dedup(&url), id],
            )?;
        }
        Ok(())
    }

    pub fn upsert_capture(&self, item: &CaptureItem) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        Self::upsert_capture_inner(&tx, item)?;
        tx.commit()?;
        Ok(())
    }

    fn upsert_capture_inner(conn: &Connection, item: &CaptureItem) -> Result<()> {
        let fm = &item.frontmatter;
        let tags_json = serde_json::to_string(&fm.tags)?;
        // Author and domain ride along in the `tags` FTS column; the summary in `body`.
        let tags_text = [
            fm.tags.join(" "),
            fm.author.clone().unwrap_or_default(),
            fm.domain.clone().unwrap_or_default(),
        ]
        .join(" ");
        let fts_body = match &fm.summary {
            Some(s) if !item.body.contains(s.as_str()) => format!("{s}\n\n{}", item.body),
            _ => item.body.clone(),
        };
        let normalized_url = fm.source_url.as_deref().map(normalize_url_for_dedup);

        conn.execute(
            r#"
            INSERT INTO captures (
                id, capture_type, title, author, source_url, attachment_path,
                captured_at, space, intent, tags_json, confidence, status, rel_path, body,
                domain, thumbnail_url, duration_secs, word_count, summary, pinned, normalized_url,
                enrichment_status
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14,
                      ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22)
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
                enrichment_status = excluded.enrichment_status
            "#,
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
            ],
        )?;

        conn.execute("DELETE FROM captures_fts WHERE id = ?1", params![fm.id])?;
        conn.execute(
            "INSERT INTO captures_fts (id, intent, title, tags, space, body) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![fm.id, fm.intent, fm.title, tags_text, fm.space, fts_body],
        )?;
        Ok(())
    }

    /// Remove a capture row and its FTS entry atomically.
    pub fn delete_capture(&self, id: &str) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute("DELETE FROM captures WHERE id = ?1", params![id])?;
        tx.execute("DELETE FROM captures_fts WHERE id = ?1", params![id])?;
        tx.commit()?;
        Ok(())
    }

    /// Remove whatever capture was indexed from `rel_path` (e.g. a file deleted outside Engram).
    pub fn delete_by_rel_path(&self, rel_path: &str) -> Result<usize> {
        let ids: Vec<String> = {
            let mut stmt = self.conn.prepare("SELECT id FROM captures WHERE rel_path = ?1")?;
            let rows = stmt.query_map(params![rel_path], |r| r.get(0))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        for id in &ids {
            self.delete_capture(id)?;
        }
        Ok(ids.len())
    }

    /// IDs currently indexed for `rel_path`.
    pub fn ids_for_rel_path(&self, rel_path: &str) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare("SELECT id FROM captures WHERE rel_path = ?1")?;
        let rows = stmt.query_map(params![rel_path], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Find an existing capture of the same link. Accepts a raw or already-normalized URL.
    /// Active captures win over archived ones.
    pub fn find_by_source_url(&self, url: &str) -> Result<Option<SearchHit>> {
        let key = normalize_url_for_dedup(url);
        let sql = format!(
            "SELECT {HIT_COLUMNS} FROM captures c WHERE c.normalized_url = ?1
             ORDER BY (c.status = 'archived') ASC, c.captured_at DESC LIMIT 1"
        );
        let found = self
            .conn
            .query_row(&sql, params![key], |r| row_to_candidate(r, None))
            .optional()?;
        Ok(found.map(|c| finish_hit(c, None, 1.0)))
    }

    /// Rebuild the entire local SQLite index from markdown files on disk.
    pub fn reindex_from_vault(&self, paths: &VaultPaths) -> Result<usize> {
        let items = list_captures(paths)?;
        let tx = self.conn.unchecked_transaction()?;
        tx.execute("DELETE FROM captures", [])?;
        tx.execute("DELETE FROM captures_fts", [])?;
        for item in &items {
            Self::upsert_capture_inner(&tx, item)?;
        }
        tx.commit()?;
        Ok(items.len())
    }

    pub fn count(&self) -> Result<usize> {
        let n: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM captures WHERE status != 'archived'",
            [],
            |r| r.get(0),
        )?;
        Ok(n as usize)
    }

    pub fn pinned_count(&self) -> Result<usize> {
        let n: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM captures WHERE status != 'archived' AND pinned = 1",
            [],
            |r| r.get(0),
        )?;
        Ok(n as usize)
    }

    /// Active capture counts per type (`video`, `tweet`, `article`, …).
    pub fn type_counts(&self) -> Result<BTreeMap<String, usize>> {
        let mut stmt = self.conn.prepare(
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

    pub fn list_recent(&self, space: Option<&str>, limit: usize) -> Result<Vec<SearchHit>> {
        self.list_filtered(&CaptureFilter {
            space: space.map(str::to_string),
            limit,
            ..Default::default()
        })
    }

    /// List captures newest-first (optionally pinned-first) matching `filter`.
    pub fn list_filtered(&self, filter: &CaptureFilter) -> Result<Vec<SearchHit>> {
        let limit = filter.limit.clamp(1, 500);
        let mut binds = Vec::new();
        let where_sql = filter.sql(&mut binds);
        let order = if filter.pinned_first {
            "c.pinned DESC, c.captured_at DESC"
        } else {
            "c.captured_at DESC"
        };
        let sql = format!(
            "SELECT {HIT_COLUMNS} FROM captures c WHERE 1=1{where_sql} ORDER BY {order} LIMIT {limit}"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(binds), |r| row_to_candidate(r, None))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(finish_hit(row?, None, 1.0));
        }
        Ok(out)
    }

    /// Hybrid search (see [`BrainIndex::search_filtered`]).
    pub fn search(
        &self,
        query: &str,
        space: Option<&str>,
        capture_type: Option<&str>,
        limit: usize,
    ) -> Result<Vec<SearchHit>> {
        self.search_with_options(query, space, capture_type, limit, false)
    }

    pub fn search_with_options(
        &self,
        query: &str,
        space: Option<&str>,
        capture_type: Option<&str>,
        limit: usize,
        include_archived: bool,
    ) -> Result<Vec<SearchHit>> {
        self.search_filtered(
            query,
            &CaptureFilter {
                space: space.map(str::to_string),
                capture_type: capture_type.map(str::to_string),
                include_archived,
                limit,
                ..Default::default()
            },
        )
    }

    /// Hybrid local retrieval:
    /// 1. boosted FTS5 (`intent` 4.0, `title` 2.5, `tags` 2.0, `space` 1.5, `body` 1.0) with concept expansion,
    /// 2. a scan of recent captures when FTS finds few candidates (typos, partial words),
    /// 3. a trigram + token-IDF cosine rerank with a pinned boost and recency tie-breaker,
    /// 4. a substring fallback (partial URLs etc.) when nothing else matched.
    pub fn search_filtered(&self, query: &str, filter: &CaptureFilter) -> Result<Vec<SearchHit>> {
        let limit = filter.limit.clamp(1, 100);
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return self.list_filtered(&CaptureFilter {
                limit,
                ..filter.clone()
            });
        }

        let plan = plan_query(trimmed);
        let mut candidates: Vec<Candidate> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();

        let match_expr = fts_match_expr(&plan);
        if !match_expr.is_empty() {
            let mut binds = vec![SqlValue::Text(match_expr)];
            let where_sql = filter.sql(&mut binds);
            let sql = format!(
                "SELECT {HIT_COLUMNS}, -bm25(captures_fts, 0.0, 4.0, 2.5, 2.0, 1.5, 1.0) AS rank_score
                 FROM captures_fts JOIN captures c ON c.id = captures_fts.id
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
                "SELECT {HIT_COLUMNS} FROM captures c WHERE 1=1{where_sql}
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

        let ranked = rerank(&plan, candidates, Utc::now());
        let hits: Vec<SearchHit> = ranked
            .into_iter()
            .take(limit)
            .map(|(score, c)| finish_hit(c, Some(&plan), score))
            .collect();
        if !hits.is_empty() {
            return Ok(hits);
        }
        self.substring_search(trimmed, filter, limit)
    }

    /// Plain substring match over intent/title/body/tags/URL, newest first.
    fn substring_search(&self, query: &str, filter: &CaptureFilter, limit: usize) -> Result<Vec<SearchHit>> {
        let like = format!(
            "%{}%",
            query.to_lowercase().replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")
        );
        let mut binds = vec![SqlValue::Text(like)];
        let where_sql = filter.sql(&mut binds);
        let sql = format!(
            "SELECT {HIT_COLUMNS} FROM captures c
             WHERE (lower(c.intent) LIKE ?1 ESCAPE '\\' OR lower(c.title) LIKE ?1 ESCAPE '\\'
                    OR lower(c.body) LIKE ?1 ESCAPE '\\' OR lower(c.tags_json) LIKE ?1 ESCAPE '\\'
                    OR lower(coalesce(c.source_url, '')) LIKE ?1 ESCAPE '\\'){where_sql}
             ORDER BY c.captured_at DESC LIMIT {limit}"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(binds), |r| row_to_candidate(r, None))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(finish_hit(row?, None, 0.5));
        }
        Ok(out)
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
        },
        body,
        fts_score,
    })
}

fn finish_hit(c: Candidate, plan: Option<&crate::hybrid::QueryPlan>, score: f64) -> SearchHit {
    let mut hit = c.hit;
    hit.score = score;
    hit.snippet = plan
        .and_then(|p| focused_snippet(&c.body, p, SNIPPET_CHARS))
        .or_else(|| hit.summary.clone().filter(|s| !s.trim().is_empty()))
        .unwrap_or_else(|| make_snippet(&c.body, SNIPPET_CHARS));
    hit
}

/// Build a clean content preview skipping metadata prefix lines (`Author:`, `Source:`, …) and headings.
fn make_snippet(body: &str, max_chars: usize) -> String {
    let content_lines: Vec<&str> = body
        .lines()
        .map(str::trim)
        .filter(|line| {
            !line.is_empty()
                && !line.starts_with("Author:")
                && !line.starts_with("Source:")
                && !line.starts_with("Channel:")
                && !line.starts_with("Video:")
                && !line.starts_with('#')
                && !line.starts_with("```")
        })
        .collect();

    let joined = if content_lines.is_empty() {
        body.split_whitespace().collect::<Vec<_>>().join(" ")
    } else {
        content_lines.join(" ")
    };

    let mut s: String = joined.chars().take(max_chars).collect();
    if joined.chars().count() > max_chars {
        s.push('…');
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use engram_core::{init_vault, save_capture_item, write_capture};
    use engram_protocol::CaptureRequest;
    use tempfile::TempDir;

    fn vault() -> (TempDir, VaultPaths) {
        let tmp = TempDir::new().unwrap();
        let cfg = init_vault(tmp.path(), vec![]).unwrap();
        let paths = VaultPaths::from_root(&cfg.vault_dir);
        (tmp, paths)
    }

    fn cap(paths: &VaultPaths, title: &str, intent: &str, content: &str, space: &str, tags: &[&str]) -> CaptureItem {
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
        let count = idx.reindex_from_vault(&paths).unwrap();
        assert_eq!(count, 2);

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
    fn snippet_skips_legacy_author_and_source_headers() {
        let body = "Author: Tuan Le (@tuanle)\nSource: https://x.com/tuanle/status/123\n\nOne of the first brands I edited videos for was a Japanese restaurant.";
        let snip = make_snippet(body, 80);
        assert!(snip.starts_with("One of the first brands"));
    }

    fn corpus(paths: &VaultPaths) -> Vec<CaptureItem> {
        vec![
            cap(paths, "Typography scale for landing pages", "use when designing marketing site hero sections",
                "A modular type scale keeps headings and body text harmonious across breakpoints.", "building", &["design"]),
            cap(paths, "Cold email teardown", "agency outreach templates",
                "Three-line cold emails with a specific observation convert better than long pitches.", "agency", &["sales"]),
            cap(paths, "Retention editing breakdown", "video pacing reference for shorts",
                "Cut every pause, add a pattern interrupt every four seconds, and open with the payoff.", "video-editing", &["hooks"]),
            cap(paths, "Rust async runtime internals", "deep dive for engram daemon work",
                "Tokio schedules tasks with a work-stealing scheduler across worker threads.", "building", &["rust"]),
            cap(paths, "Sourdough starter guide", "weekend baking",
                "Feed the starter twice a day with equal parts flour and water by weight.", "personal", &[]),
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
            assert_eq!(hits[0].id, items[want].frontmatter.id, "query {q:?} ranked {:?}", hits.iter().map(|h| &h.title).collect::<Vec<_>>());
        }
    }

    #[test]
    fn concept_expansion_and_multi_concept_queries() {
        let (_tmp, paths) = vault();
        let items = corpus(&paths);
        let idx = BrainIndex::open(&paths.index_db).unwrap();
        idx.reindex_from_vault(&paths).unwrap();

        // "hook" never appears in the retention capture's body/title, only via tag + concept group.
        let hits = idx.search("good hooks for my reels", None, None, 5).unwrap();
        assert_eq!(hits[0].id, items[2].frontmatter.id);

        // "ui" is not in any capture; concept expansion maps it to design/typography.
        let hits = idx.search("ui", None, None, 5).unwrap();
        assert_eq!(hits[0].id, items[0].frontmatter.id);

        // Partial phrase + snippet focused on the match.
        let hits = idx.search("work-stealing", None, None, 5).unwrap();
        assert_eq!(hits[0].id, items[3].frontmatter.id);
        assert!(hits[0].snippet.contains("work-stealing"), "{}", hits[0].snippet);

        // Unrelated gibberish returns nothing rather than random captures.
        assert!(idx.search("zxqv", None, None, 5).unwrap().is_empty());
    }

    #[test]
    fn pins_boost_and_filter() {
        let (_tmp, paths) = vault();
        let mut a = cap(&paths, "Hook ideas A", "hooks for shorts", "hook list one", "video-editing", &[]);
        a.frontmatter.captured_at = Utc::now() - chrono::Duration::days(3);
        save_capture_item(&paths, &a).unwrap();
        let b = cap(&paths, "Hook ideas B", "hooks for shorts", "hook list one", "video-editing", &[]);
        let idx = BrainIndex::open(&paths.index_db).unwrap();
        idx.reindex_from_vault(&paths).unwrap();

        // B is newer, so it wins the recency tie-break until A is pinned.
        let hits = idx.search("hook ideas", None, None, 5).unwrap();
        assert_eq!(hits[0].id, b.frontmatter.id);

        a.frontmatter.pinned = true;
        save_capture_item(&paths, &a).unwrap();
        idx.upsert_capture(&a).unwrap();
        let hits = idx.search("hook ideas", None, None, 5).unwrap();
        assert_eq!(hits[0].id, a.frontmatter.id);
        assert!(hits[0].pinned);

        let pinned = idx
            .search_filtered("hook", &CaptureFilter { pinned_only: true, ..Default::default() })
            .unwrap();
        assert_eq!(pinned.len(), 1);
        let listed = idx
            .list_filtered(&CaptureFilter { pinned_only: true, ..Default::default() })
            .unwrap();
        assert_eq!(listed.len(), 1);
        let pinned_first = idx
            .list_filtered(&CaptureFilter { pinned_first: true, ..Default::default() })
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
        assert!(idx.find_by_source_url("https://youtube.com/watch?v=other").unwrap().is_none());

        idx.delete_capture(&item.frontmatter.id).unwrap();
        assert_eq!(idx.count().unwrap(), 0);
        assert!(idx.search("classic", None, None, 5).unwrap().is_empty());
        assert!(idx.find_by_source_url("https://youtu.be/dQw4w9WgXcQ").unwrap().is_none());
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
        let hit = idx.find_by_source_url("https://example.com/a").unwrap().unwrap();
        assert_eq!(hit.id, "01OLD");
        assert!(!hit.pinned);
        assert!(hit.enrichment_status.is_none());
        assert_eq!(idx.list_recent(None, 10).unwrap().len(), 1);
        // Re-opening is idempotent.
        drop(idx);
        BrainIndex::open(&db).unwrap();
    }

    #[test]
    fn enrichment_status_roundtrips_through_index() {
        let (_tmp, paths) = vault();
        let mut item = cap(&paths, "Slow article", "read later", "https://example.com/a", "inbox", &[]);
        item.frontmatter.enrichment_status = Some("pending".into());
        let idx = BrainIndex::open(&paths.index_db).unwrap();
        idx.upsert_capture(&item).unwrap();
        let hits = idx.list_filtered(&CaptureFilter::default()).unwrap();
        assert_eq!(hits[0].enrichment_status.as_deref(), Some("pending"));

        item.frontmatter.enrichment_status = Some("done".into());
        idx.upsert_capture(&item).unwrap();
        let hit = idx.search("slow article", None, None, 5).unwrap().remove(0);
        assert_eq!(hit.enrichment_status.as_deref(), Some("done"));
    }

    #[test]
    fn archived_excluded_unless_requested() {
        let (_tmp, paths) = vault();
        let mut item = cap(&paths, "Archived pacing note", "pacing", "fast cuts", "video-editing", &[]);
        item.frontmatter.status = "archived".into();
        let idx = BrainIndex::open(&paths.index_db).unwrap();
        idx.upsert_capture(&item).unwrap();
        assert!(idx.search("pacing", None, None, 5).unwrap().is_empty());
        assert_eq!(idx.search_with_options("pacing", None, None, 5, true).unwrap().len(), 1);
        let listed = idx
            .list_filtered(&CaptureFilter { include_archived: true, ..Default::default() })
            .unwrap();
        assert_eq!(listed.len(), 1);
    }
}
