use anyhow::{Context, Result};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use engram_protocol::{
    PullChangesResponse, PushCommitRequest, PushCommitResponse, RegisterDeviceRequest,
    RegisterDeviceResponse, SyncEntryMeta,
};
use rusqlite::{params, Connection, OptionalExtension};
use sqlx::{PgPool, Row};
use std::path::Path;
use std::sync::Mutex;
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct AuthContext {
    pub vault_id: String,
    pub device_id: String,
}

#[async_trait]
pub trait MetadataStore: Send + Sync {
    async fn register_device(&self, req: RegisterDeviceRequest) -> Result<RegisterDeviceResponse>;
    async fn authenticate(&self, token: &str) -> Result<Option<AuthContext>>;
    async fn pull_changes(&self, vault_id: &str, since_rev: i64) -> Result<PullChangesResponse>;
    async fn commit_entry(
        &self,
        vault_id: &str,
        req: PushCommitRequest,
    ) -> Result<PushCommitResponse>;
}

// ============================================================================
// Local SQLite Metadata Store (zero-config dev & self-hosting)
// ============================================================================

pub struct SqliteMetadataStore {
    conn: Mutex<Connection>,
}

impl SqliteMetadataStore {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        if let Some(parent) = path.as_ref().parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path.as_ref())
            .with_context(|| format!("failed to open server db {}", path.as_ref().display()))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS vaults (
                vault_id TEXT PRIMARY KEY,
                key_salt_b64 TEXT NOT NULL,
                latest_rev INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS devices (
                auth_token TEXT PRIMARY KEY,
                device_id TEXT NOT NULL,
                device_name TEXT NOT NULL,
                vault_id TEXT NOT NULL,
                created_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS entries (
                vault_id TEXT NOT NULL,
                rel_path TEXT NOT NULL,
                rev INTEGER NOT NULL,
                blob_key TEXT NOT NULL,
                ciphertext_hash TEXT NOT NULL,
                plaintext_hash TEXT NOT NULL,
                size_bytes INTEGER NOT NULL,
                deleted INTEGER NOT NULL,
                device_id TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                PRIMARY KEY (vault_id, rel_path)
            );

            CREATE INDEX IF NOT EXISTS idx_entries_vault_rev ON entries(vault_id, rev);
            "#,
        )?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }
}

#[async_trait]
impl MetadataStore for SqliteMetadataStore {
    async fn register_device(&self, req: RegisterDeviceRequest) -> Result<RegisterDeviceResponse> {
        let conn = self.conn.lock().unwrap();
        let now = Utc::now().to_rfc3339();

        let existing: Option<(String, i64)> = conn
            .query_row(
                "SELECT key_salt_b64, latest_rev FROM vaults WHERE vault_id = ?1",
                params![req.vault_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;

        let (key_salt_b64, latest_rev) = match existing {
            Some(pair) => pair,
            None => {
                conn.execute(
                    "INSERT INTO vaults (vault_id, key_salt_b64, latest_rev, created_at) VALUES (?1, ?2, 0, ?3)",
                    params![req.vault_id, req.key_salt_b64, now],
                )?;
                (req.key_salt_b64.clone(), 0)
            }
        };

        let auth_token = format!("eng_{}", Uuid::new_v4().simple());
        conn.execute(
            "INSERT INTO devices (auth_token, device_id, device_name, vault_id, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![auth_token, req.device_id, req.device_name, req.vault_id, now],
        )?;

        Ok(RegisterDeviceResponse {
            auth_token,
            vault_id: req.vault_id,
            key_salt_b64,
            latest_rev,
        })
    }

    async fn authenticate(&self, token: &str) -> Result<Option<AuthContext>> {
        let conn = self.conn.lock().unwrap();
        let res = conn
            .query_row(
                "SELECT vault_id, device_id FROM devices WHERE auth_token = ?1",
                params![token],
                |r| {
                    Ok(AuthContext {
                        vault_id: r.get(0)?,
                        device_id: r.get(1)?,
                    })
                },
            )
            .optional()?;
        Ok(res)
    }

    async fn pull_changes(&self, vault_id: &str, since_rev: i64) -> Result<PullChangesResponse> {
        let conn = self.conn.lock().unwrap();
        let latest_rev: i64 = conn
            .query_row(
                "SELECT latest_rev FROM vaults WHERE vault_id = ?1",
                params![vault_id],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(0);

        let mut stmt = conn.prepare(
            "SELECT rel_path, rev, blob_key, ciphertext_hash, plaintext_hash, size_bytes, deleted, device_id, updated_at
             FROM entries WHERE vault_id = ?1 AND rev > ?2 ORDER BY rev ASC",
        )?;
        let rows = stmt.query_map(params![vault_id, since_rev], |r| {
            let updated_raw: String = r.get(8)?;
            let updated_at = DateTime::parse_from_rfc3339(&updated_raw)
                .map(|dt| dt.with_timezone(&Utc))
                .unwrap_or_else(|_| Utc::now());
            Ok(SyncEntryMeta {
                rel_path: r.get(0)?,
                rev: r.get(1)?,
                blob_key: r.get(2)?,
                ciphertext_hash: r.get(3)?,
                plaintext_hash: r.get(4)?,
                size_bytes: r.get::<_, i64>(5)? as u64,
                deleted: r.get::<_, i64>(6)? != 0,
                device_id: r.get(7)?,
                updated_at,
            })
        })?;
        let mut entries = Vec::new();
        for row in rows {
            entries.push(row?);
        }

        Ok(PullChangesResponse {
            latest_rev,
            entries,
        })
    }

    async fn commit_entry(
        &self,
        vault_id: &str,
        req: PushCommitRequest,
    ) -> Result<PushCommitResponse> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;

        let existing: Option<SyncEntryMeta> = tx
            .query_row(
                "SELECT rel_path, rev, blob_key, ciphertext_hash, plaintext_hash, size_bytes, deleted, device_id, updated_at
                 FROM entries WHERE vault_id = ?1 AND rel_path = ?2",
                params![vault_id, req.rel_path],
                |r| {
                    let updated_raw: String = r.get(8)?;
                    let updated_at = DateTime::parse_from_rfc3339(&updated_raw)
                        .map(|dt| dt.with_timezone(&Utc))
                        .unwrap_or_else(|_| Utc::now());
                    Ok(SyncEntryMeta {
                        rel_path: r.get(0)?,
                        rev: r.get(1)?,
                        blob_key: r.get(2)?,
                        ciphertext_hash: r.get(3)?,
                        plaintext_hash: r.get(4)?,
                        size_bytes: r.get::<_, i64>(5)? as u64,
                        deleted: r.get::<_, i64>(6)? != 0,
                        device_id: r.get(7)?,
                        updated_at,
                    })
                },
            )
            .optional()?;

        if let Some(server_entry) = existing {
            if server_entry.rev != req.base_rev && server_entry.plaintext_hash != req.plaintext_hash
            {
                return Ok(PushCommitResponse::Conflict { server_entry });
            }
        }

        tx.execute(
            "UPDATE vaults SET latest_rev = latest_rev + 1 WHERE vault_id = ?1",
            params![vault_id],
        )?;
        let new_rev: i64 = tx.query_row(
            "SELECT latest_rev FROM vaults WHERE vault_id = ?1",
            params![vault_id],
            |r| r.get(0),
        )?;

        let updated_at = Utc::now();
        let updated_str = updated_at.to_rfc3339();
        tx.execute(
            r#"
            INSERT INTO entries (
                vault_id, rel_path, rev, blob_key, ciphertext_hash,
                plaintext_hash, size_bytes, deleted, device_id, updated_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
            ON CONFLICT(vault_id, rel_path) DO UPDATE SET
                rev = excluded.rev,
                blob_key = excluded.blob_key,
                ciphertext_hash = excluded.ciphertext_hash,
                plaintext_hash = excluded.plaintext_hash,
                size_bytes = excluded.size_bytes,
                deleted = excluded.deleted,
                device_id = excluded.device_id,
                updated_at = excluded.updated_at
            "#,
            params![
                vault_id,
                req.rel_path,
                new_rev,
                req.blob_key,
                req.ciphertext_hash,
                req.plaintext_hash,
                req.size_bytes as i64,
                if req.deleted { 1 } else { 0 },
                req.device_id,
                updated_str,
            ],
        )?;
        tx.commit()?;

        Ok(PushCommitResponse::Committed {
            entry: SyncEntryMeta {
                rel_path: req.rel_path,
                rev: new_rev,
                blob_key: req.blob_key,
                ciphertext_hash: req.ciphertext_hash,
                plaintext_hash: req.plaintext_hash,
                size_bytes: req.size_bytes,
                deleted: req.deleted,
                device_id: req.device_id,
                updated_at,
            },
        })
    }
}

// ============================================================================
// Neon / Postgres Metadata Store (activated automatically via DATABASE_URL)
// ============================================================================

pub struct PostgresMetadataStore {
    pool: PgPool,
}

impl PostgresMetadataStore {
    pub async fn connect(database_url: &str) -> Result<Self> {
        let pool = PgPool::connect(database_url)
            .await
            .context("failed to connect to Postgres / Neon")?;
        let store = Self { pool };
        store.migrate().await?;
        Ok(store)
    }

    async fn migrate(&self) -> Result<()> {
        for stmt in [
            r#"
            CREATE TABLE IF NOT EXISTS vaults (
                vault_id TEXT PRIMARY KEY,
                key_salt_b64 TEXT NOT NULL,
                latest_rev BIGINT NOT NULL DEFAULT 0,
                created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
            )
            "#,
            r#"
            CREATE TABLE IF NOT EXISTS devices (
                auth_token TEXT PRIMARY KEY,
                device_id TEXT NOT NULL,
                device_name TEXT NOT NULL,
                vault_id TEXT NOT NULL REFERENCES vaults(vault_id) ON DELETE CASCADE,
                created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
            )
            "#,
            r#"
            CREATE TABLE IF NOT EXISTS entries (
                vault_id TEXT NOT NULL REFERENCES vaults(vault_id) ON DELETE CASCADE,
                rel_path TEXT NOT NULL,
                rev BIGINT NOT NULL,
                blob_key TEXT NOT NULL,
                ciphertext_hash TEXT NOT NULL,
                plaintext_hash TEXT NOT NULL,
                size_bytes BIGINT NOT NULL,
                deleted BOOLEAN NOT NULL DEFAULT FALSE,
                device_id TEXT NOT NULL,
                updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
                PRIMARY KEY (vault_id, rel_path)
            )
            "#,
            "CREATE INDEX IF NOT EXISTS idx_entries_vault_rev ON entries(vault_id, rev)",
        ] {
            sqlx::query(stmt).execute(&self.pool).await?;
        }
        Ok(())
    }
}

#[async_trait]
impl MetadataStore for PostgresMetadataStore {
    async fn register_device(&self, req: RegisterDeviceRequest) -> Result<RegisterDeviceResponse> {
        let row = sqlx::query(
            "INSERT INTO vaults (vault_id, key_salt_b64) VALUES ($1, $2)
             ON CONFLICT (vault_id) DO UPDATE SET vault_id = EXCLUDED.vault_id
             RETURNING key_salt_b64, latest_rev",
        )
        .bind(&req.vault_id)
        .bind(&req.key_salt_b64)
        .fetch_one(&self.pool)
        .await?;

        let key_salt_b64: String = row.get("key_salt_b64");
        let latest_rev: i64 = row.get("latest_rev");
        let auth_token = format!("eng_{}", Uuid::new_v4().simple());

        sqlx::query(
            "INSERT INTO devices (auth_token, device_id, device_name, vault_id) VALUES ($1, $2, $3, $4)",
        )
        .bind(&auth_token)
        .bind(&req.device_id)
        .bind(&req.device_name)
        .bind(&req.vault_id)
        .execute(&self.pool)
        .await?;

        Ok(RegisterDeviceResponse {
            auth_token,
            vault_id: req.vault_id,
            key_salt_b64,
            latest_rev,
        })
    }

    async fn authenticate(&self, token: &str) -> Result<Option<AuthContext>> {
        let row = sqlx::query("SELECT vault_id, device_id FROM devices WHERE auth_token = $1")
            .bind(token)
            .fetch_optional(&self.pool)
            .await?;

        Ok(row.map(|r| AuthContext {
            vault_id: r.get("vault_id"),
            device_id: r.get("device_id"),
        }))
    }

    async fn pull_changes(&self, vault_id: &str, since_rev: i64) -> Result<PullChangesResponse> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
            .execute(&mut *tx)
            .await?;

        let latest_rev: i64 = sqlx::query_scalar("SELECT latest_rev FROM vaults WHERE vault_id = $1")
            .bind(vault_id)
            .fetch_optional(&mut *tx)
            .await?
            .unwrap_or(0);

        let rows = sqlx::query(
            "SELECT rel_path, rev, blob_key, ciphertext_hash, plaintext_hash, size_bytes, deleted, device_id, updated_at
             FROM entries WHERE vault_id = $1 AND rev > $2 ORDER BY rev ASC",
        )
        .bind(vault_id)
        .bind(since_rev)
        .fetch_all(&mut *tx)
        .await?;

        tx.commit().await?;

        let entries = rows
            .into_iter()
            .map(|r| SyncEntryMeta {
                rel_path: r.get("rel_path"),
                rev: r.get("rev"),
                blob_key: r.get("blob_key"),
                ciphertext_hash: r.get("ciphertext_hash"),
                plaintext_hash: r.get("plaintext_hash"),
                size_bytes: r.get::<i64, _>("size_bytes") as u64,
                deleted: r.get("deleted"),
                device_id: r.get("device_id"),
                updated_at: r.get("updated_at"),
            })
            .collect();

        Ok(PullChangesResponse {
            latest_rev,
            entries,
        })
    }

    async fn commit_entry(
        &self,
        vault_id: &str,
        req: PushCommitRequest,
    ) -> Result<PushCommitResponse> {
        let mut tx = self.pool.begin().await?;

        // Lock the vault row first so all commits for this vault serialize strictly.
        // Without this, `SELECT ... FROM entries ... FOR UPDATE` locks nothing on a new path
        // and two concurrent creates both pass and the second overwrites the first (F4).
        sqlx::query("SELECT latest_rev FROM vaults WHERE vault_id = $1 FOR UPDATE")
            .bind(vault_id)
            .fetch_one(&mut *tx)
            .await?;

        let existing = sqlx::query(
            "SELECT rel_path, rev, blob_key, ciphertext_hash, plaintext_hash, size_bytes, deleted, device_id, updated_at
             FROM entries WHERE vault_id = $1 AND rel_path = $2 FOR UPDATE",
        )
        .bind(vault_id)
        .bind(&req.rel_path)
        .fetch_optional(&mut *tx)
        .await?;

        if let Some(r) = existing {
            let server_entry = SyncEntryMeta {
                rel_path: r.get("rel_path"),
                rev: r.get("rev"),
                blob_key: r.get("blob_key"),
                ciphertext_hash: r.get("ciphertext_hash"),
                plaintext_hash: r.get("plaintext_hash"),
                size_bytes: r.get::<i64, _>("size_bytes") as u64,
                deleted: r.get("deleted"),
                device_id: r.get("device_id"),
                updated_at: r.get("updated_at"),
            };
            if server_entry.rev != req.base_rev && server_entry.plaintext_hash != req.plaintext_hash
            {
                tx.rollback().await?;
                return Ok(PushCommitResponse::Conflict { server_entry });
            }
        }

        let new_rev: i64 = sqlx::query_scalar(
            "UPDATE vaults SET latest_rev = latest_rev + 1 WHERE vault_id = $1 RETURNING latest_rev",
        )
        .bind(vault_id)
        .fetch_one(&mut *tx)
        .await?;

        let updated_at = Utc::now();
        sqlx::query(
            r#"
            INSERT INTO entries (
                vault_id, rel_path, rev, blob_key, ciphertext_hash,
                plaintext_hash, size_bytes, deleted, device_id, updated_at
            ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
            ON CONFLICT (vault_id, rel_path) DO UPDATE SET
                rev = EXCLUDED.rev,
                blob_key = EXCLUDED.blob_key,
                ciphertext_hash = EXCLUDED.ciphertext_hash,
                plaintext_hash = EXCLUDED.plaintext_hash,
                size_bytes = EXCLUDED.size_bytes,
                deleted = EXCLUDED.deleted,
                device_id = EXCLUDED.device_id,
                updated_at = EXCLUDED.updated_at
            "#,
        )
        .bind(vault_id)
        .bind(&req.rel_path)
        .bind(new_rev)
        .bind(&req.blob_key)
        .bind(&req.ciphertext_hash)
        .bind(&req.plaintext_hash)
        .bind(req.size_bytes as i64)
        .bind(req.deleted)
        .bind(&req.device_id)
        .bind(updated_at)
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;

        Ok(PushCommitResponse::Committed {
            entry: SyncEntryMeta {
                rel_path: req.rel_path,
                rev: new_rev,
                blob_key: req.blob_key,
                ciphertext_hash: req.ciphertext_hash,
                plaintext_hash: req.plaintext_hash,
                size_bytes: req.size_bytes,
                deleted: req.deleted,
                device_id: req.device_id,
                updated_at,
            },
        })
    }
}
