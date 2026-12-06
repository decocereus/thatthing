use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use engram_core::{list_captures, VaultPaths};
use engram_protocol::{CaptureItem, CaptureType, SearchHit, SpaceCount, SpaceDef};
use rusqlite::{params, Connection};
use std::collections::BTreeMap;
use std::path::Path;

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
        // Lightweight forward migration if an existing DB was created before `author` existed.
        let _ = self
            .conn
            .execute("ALTER TABLE captures ADD COLUMN author TEXT", []);
        Ok(())
    }

    pub fn upsert_capture(&self, item: &CaptureItem) -> Result<()> {
        let fm = &item.frontmatter;
        let tags_json = serde_json::to_string(&fm.tags)?;
        let tags_text = fm.tags.join(" ");

        self.conn.execute(
            r#"
            INSERT INTO captures (
                id, capture_type, title, author, source_url, attachment_path,
                captured_at, space, intent, tags_json, confidence, status, rel_path, body
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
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
                body = excluded.body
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
            ],
        )?;

        self.conn
            .execute("DELETE FROM captures_fts WHERE id = ?1", params![fm.id])?;
        self.conn.execute(
            "INSERT INTO captures_fts (id, intent, title, tags, space, body) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![fm.id, fm.intent, fm.title, tags_text, fm.space, item.body],
        )?;
        Ok(())
    }

    /// Rebuild the entire local SQLite index from markdown files on disk.
    pub fn reindex_from_vault(&self, paths: &VaultPaths) -> Result<usize> {
        let items = list_captures(paths)?;
        self.conn.execute("DELETE FROM captures", [])?;
        self.conn.execute("DELETE FROM captures_fts", [])?;
        for item in &items {
            self.upsert_capture(item)?;
        }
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

    pub fn list_recent(&self, space: Option<&str>, limit: usize) -> Result<Vec<SearchHit>> {
        let limit = limit.clamp(1, 200) as i64;
        let mut out = Vec::new();
        if let Some(sp) = space {
            let mut stmt = self.conn.prepare(
                "SELECT id, capture_type, title, author, space, intent, tags_json, source_url, captured_at, confidence, status, body
                 FROM captures WHERE status != 'archived' AND space = ?1 ORDER BY captured_at DESC LIMIT ?2",
            )?;
            let rows = stmt.query_map(params![sp, limit], row_to_recent_hit)?;
            for row in rows {
                out.push(row?);
            }
        } else {
            let mut stmt = self.conn.prepare(
                "SELECT id, capture_type, title, author, space, intent, tags_json, source_url, captured_at, confidence, status, body
                 FROM captures WHERE status != 'archived' ORDER BY captured_at DESC LIMIT ?1",
            )?;
            let rows = stmt.query_map(params![limit], row_to_recent_hit)?;
            for row in rows {
                out.push(row?);
            }
        }
        Ok(out)
    }

    /// Fast boosted FTS5 search: `intent` (4x), `title` (2.5x), `tags` (2x), `space` (1.5x), `body` (1x).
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
        let limit = limit.clamp(1, 100);
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return self.list_recent(space, limit);
        }

        let fts_query = build_fts_query(trimmed);
        if !fts_query.is_empty() {
            let mut sql = String::from(
                "SELECT c.id, c.capture_type, c.title, c.author, c.space, c.intent, c.tags_json,
                        c.source_url, c.captured_at, c.confidence, c.status, c.body,
                        -bm25(captures_fts, 0.0, 4.0, 2.5, 2.0, 1.5, 1.0) AS rank_score
                 FROM captures_fts
                 JOIN captures c ON c.id = captures_fts.id
                 WHERE captures_fts MATCH ?1",
            );
            if !include_archived {
                sql.push_str(" AND c.status != 'archived'");
            }
            let mut bind_vals: Vec<String> = vec![fts_query];
            if let Some(sp) = space {
                bind_vals.push(sp.to_string());
                sql.push_str(&format!(" AND c.space = ?{}", bind_vals.len()));
            }
            if let Some(ct) = capture_type {
                bind_vals.push(ct.to_string());
                sql.push_str(&format!(" AND c.capture_type = ?{}", bind_vals.len()));
            }
            sql.push_str(&format!(" ORDER BY rank_score DESC LIMIT {}", limit));

            let mut stmt = self.conn.prepare(&sql)?;
            let params_refs: Vec<&dyn rusqlite::ToSql> =
                bind_vals.iter().map(|s| s as &dyn rusqlite::ToSql).collect();
            let rows = stmt.query_map(params_refs.as_slice(), |r| {
                let tags_json: String = r.get(6)?;
                let tags: Vec<String> = serde_json::from_str(&tags_json).unwrap_or_default();
                let captured_raw: String = r.get(8)?;
                let captured_at = DateTime::parse_from_rfc3339(&captured_raw)
                    .map(|dt| dt.with_timezone(&Utc))
                    .unwrap_or_else(|_| Utc::now());
                let body: String = r.get(11)?;
                Ok(SearchHit {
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
                    score: r.get::<_, f64>(12)?,
                    snippet: make_snippet(&body, 180),
                })
            })?;

            let mut hits = Vec::new();
            for row in rows {
                hits.push(row?);
            }
            if !hits.is_empty() {
                return Ok(hits);
            }
        }

        // Fallback LIKE search if FTS query had no matches (e.g. partial URL or substring).
        let like = format!("%{}%", trimmed.to_ascii_lowercase());
        let archived_clause = if include_archived {
            ""
        } else {
            " AND status != 'archived'"
        };
        let sql = format!(
            "SELECT id, capture_type, title, author, space, intent, tags_json, source_url, captured_at, confidence, status, body
             FROM captures
             WHERE (lower(intent) LIKE ?1 OR lower(title) LIKE ?1 OR lower(body) LIKE ?1 OR lower(tags_json) LIKE ?1)
               {archived_clause}
               AND (?2 IS NULL OR space = ?2)
               AND (?3 IS NULL OR capture_type = ?3)
             ORDER BY captured_at DESC LIMIT ?4"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(
            params![like, space, capture_type, limit as i64],
            row_to_recent_hit,
        )?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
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

fn row_to_recent_hit(r: &rusqlite::Row<'_>) -> rusqlite::Result<SearchHit> {
    let tags_json: String = r.get(6)?;
    let tags: Vec<String> = serde_json::from_str(&tags_json).unwrap_or_default();
    let captured_raw: String = r.get(8)?;
    let captured_at = DateTime::parse_from_rfc3339(&captured_raw)
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now());
    let body: String = r.get(11)?;
    Ok(SearchHit {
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
        score: 1.0,
        snippet: make_snippet(&body, 180),
    })
}

fn build_fts_query(raw: &str) -> String {
    let stop = [
        "the", "and", "for", "that", "this", "with", "when", "show", "me", "my", "ask", "about",
        "from", "what", "saved", "save",
    ];
    let tokens: Vec<String> = raw
        .split(|c: char| !c.is_ascii_alphanumeric())
        .map(|t| t.to_ascii_lowercase())
        .filter(|t| t.len() >= 2 && !stop.contains(&t.as_str()))
        .collect();

    if tokens.is_empty() {
        raw.split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|t| !t.is_empty())
            .map(|t| format!("\"{}\"*", t.to_ascii_lowercase()))
            .collect::<Vec<_>>()
            .join(" OR ")
    } else {
        tokens
            .into_iter()
            .map(|t| format!("\"{t}\"*"))
            .collect::<Vec<_>>()
            .join(" OR ")
    }
}

/// Build a clean content preview skipping legacy metadata prefix lines (`Author:`, `Source:`, `Channel:`, `Video:`).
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
    use engram_core::{init_vault, write_capture};
    use engram_protocol::CaptureRequest;
    use tempfile::TempDir;

    #[test]
    fn boosted_fts_recalls_video_editing_inspo() {
        let tmp = TempDir::new().unwrap();
        let cfg = init_vault(tmp.path(), vec![]).unwrap();
        let paths = VaultPaths::from_root(&cfg.vault_dir);

        let c1 = write_capture(
            &paths,
            &CaptureRequest {
                content: "https://youtube.com/watch?v=hook123".into(),
                intent: "save this video and show me when I ask for video editing inspiration"
                    .into(),
                title: Some("Insane 3-second retention hook edit".into()),
                author: Some("Creator".into()),
                source_url: None,
                space: None,
                capture_type: None,
                tags: vec!["pacing".into(), "hooks".into()],
                attachment_path: None,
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
                author: None,
                source_url: None,
                space: None,
                capture_type: None,
                tags: vec!["sales".into()],
                attachment_path: None,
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
        assert!((hits[0].confidence - 0.94).abs() < 0.01);
    }

    #[test]
    fn snippet_skips_legacy_author_and_source_headers() {
        let body = "Author: Tuan Le (@tuanle)\nSource: https://x.com/tuanle/status/123\n\nOne of the first brands I edited videos for was a Japanese restaurant.";
        let snip = make_snippet(body, 80);
        assert!(snip.starts_with("One of the first brands"));
    }
}
