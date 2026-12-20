use chrono::{DateTime, Duration, Utc};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum VaultError {
    #[error("SQLite error: {0}")]
    Db(#[from] rusqlite::Error),
    #[error("IO error at {path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("Session '{0}' not found")]
    SessionNotFound(String),
    #[error("Session '{session_id}' is cooling-locked until {cooling_until} (prevents premature irreversible purge)")]
    CoolingLocked {
        session_id: String,
        cooling_until: String,
    },
    #[error("Session '{session_id}' cannot transition from {from:?} to {to:?}")]
    InvalidState {
        session_id: String,
        from: VaultStatus,
        to: VaultStatus,
    },
}

pub type VaultResult<T> = Result<T, VaultError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VaultMode {
    SameVolume,
    CrossVolume,
    RecycleBin,
    PermanentDelete,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VaultStatus {
    Active,
    RolledBack,
    Purging,
    Purged,
}

impl VaultStatus {
    fn as_str(&self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::RolledBack => "rolled_back",
            Self::Purging => "purging",
            Self::Purged => "purged",
        }
    }

    fn from_str(s: &str) -> Self {
        match s {
            "rolled_back" => Self::RolledBack,
            "purging" => Self::Purging,
            "purged" => Self::Purged,
            _ => Self::Active,
        }
    }
}

impl VaultMode {
    fn as_str(&self) -> &'static str {
        match self {
            Self::SameVolume => "same_volume",
            Self::CrossVolume => "cross_volume",
            Self::RecycleBin => "recycle_bin",
            Self::PermanentDelete => "permanent_delete",
        }
    }

    fn from_str(s: &str) -> Self {
        match s {
            "cross_volume" => Self::CrossVolume,
            "recycle_bin" => Self::RecycleBin,
            "permanent_delete" => Self::PermanentDelete,
            _ => Self::SameVolume,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VaultSession {
    pub session_id: String,
    pub created_at: DateTime<Utc>,
    pub plan_hash: String,
    pub mode: VaultMode,
    pub vault_root: String,
    pub cooling_until: DateTime<Utc>,
    pub total_bytes: u64,
    pub item_count: u64,
    pub status: VaultStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VaultItem {
    pub id: i64,
    pub session_id: String,
    pub rule_id: String,
    pub orig_path: String,
    pub vault_path: String,
    pub is_dir: bool,
    pub size_bytes: u64,
    pub moved_at: DateTime<Utc>,
    pub item_status: String,
}

pub struct VaultStore {
    pub(crate) conn: Connection,
    pub(crate) db_path: PathBuf,
}

impl VaultStore {
    pub fn open_read_only(db_path: &Path) -> VaultResult<Self> {
        Ok(Self {
            conn: Connection::open_with_flags(db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?,
            db_path: db_path.to_owned(),
        })
    }

    /// Only read recovery records. Analysis history can be discarded independently.
    pub fn previous_locations(&self) -> VaultResult<Vec<(String, String, bool)>> {
        if !self.conn.table_exists(None, "vault_items")? {
            return Ok(Vec::new());
        }
        let mut statement = self.conn.prepare(
            "SELECT DISTINCT orig_path, session_id, item_status='restored'
             FROM vault_items WHERE item_status='restored' OR
             (item_status='quarantined' AND julianday(moved_at) >= julianday('now','-30 days'))",
        )?;
        let rows = statement.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn is_rebuilt_recovery_index(&self) -> VaultResult<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = 'rebuilt_recovery_index')",
            [], |row| row.get(0),
        )?)
    }
    pub fn active_bytes_for_rule(&self, rule_id: &str) -> VaultResult<u64> {
        let bytes: i64 = self.conn.query_row(
            "SELECT COALESCE(SUM(i.size_bytes), 0)
             FROM vault_items i JOIN vault_sessions s USING(session_id)
             WHERE i.rule_id = ?1
               AND i.item_status IN ('moving', 'verified', 'quarantined')
               AND s.status IN ('active', 'purging')",
            [rule_id],
            |row| row.get(0),
        )?;
        Ok(bytes.max(0) as u64)
    }

    pub fn open(db_path: &Path) -> VaultResult<Self> {
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent).map_err(|source| VaultError::Io {
                path: parent.to_string_lossy().to_string(),
                source,
            })?;
        }
        let conn = Connection::open(db_path)?;
        conn.execute_batch(
            "
            PRAGMA journal_mode = WAL;
            PRAGMA synchronous = FULL;
            PRAGMA temp_store = MEMORY;
            PRAGMA cache_size = -16000;
            PRAGMA foreign_keys = ON;

            CREATE TABLE IF NOT EXISTS vault_sessions (
                session_id TEXT PRIMARY KEY,
                created_at TEXT NOT NULL,
                plan_hash TEXT NOT NULL,
                mode TEXT NOT NULL,
                vault_root TEXT NOT NULL,
                cooling_until TEXT NOT NULL,
                total_bytes INTEGER NOT NULL DEFAULT 0,
                item_count INTEGER NOT NULL DEFAULT 0,
                status TEXT NOT NULL DEFAULT 'active'
            );

            CREATE TABLE IF NOT EXISTS vault_items (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id TEXT NOT NULL REFERENCES vault_sessions(session_id),
                rule_id TEXT NOT NULL,
                orig_path TEXT NOT NULL,
                vault_path TEXT NOT NULL,
                is_dir INTEGER NOT NULL,
                size_bytes INTEGER NOT NULL,
                moved_at TEXT NOT NULL,
                item_status TEXT NOT NULL DEFAULT 'quarantined'
            );

            CREATE INDEX IF NOT EXISTS idx_vault_items_session
                ON vault_items (session_id);
            ",
        )?;
        Ok(Self {
            conn,
            db_path: db_path.to_path_buf(),
        })
    }

    pub fn create_session(
        &self,
        session_id: &str,
        plan_hash: &str,
        mode: VaultMode,
        vault_root: &str,
        cooling_hours: i64,
    ) -> VaultResult<VaultSession> {
        let now = Utc::now();
        let cooling_until = now + Duration::hours(cooling_hours.max(0));
        self.conn.execute(
            "INSERT INTO vault_sessions
             (session_id, created_at, plan_hash, mode, vault_root, cooling_until, total_bytes, item_count, status)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, 0, 'active')",
            params![
                session_id,
                now.to_rfc3339(),
                plan_hash,
                mode.as_str(),
                vault_root,
                cooling_until.to_rfc3339(),
            ],
        )?;
        Ok(VaultSession {
            session_id: session_id.to_string(),
            created_at: now,
            plan_hash: plan_hash.to_string(),
            mode,
            vault_root: vault_root.to_string(),
            cooling_until,
            total_bytes: 0,
            item_count: 0,
            status: VaultStatus::Active,
        })
    }

    pub fn record_item(
        &self,
        session_id: &str,
        rule_id: &str,
        orig_path: &str,
        vault_path: &str,
        is_dir: bool,
        size_bytes: u64,
    ) -> VaultResult<()> {
        let id = self.stage_item(
            session_id, rule_id, orig_path, vault_path, is_dir, size_bytes,
        )?;
        self.complete_item(id, size_bytes)
    }

    pub(crate) fn stage_item(
        &self,
        session_id: &str,
        rule_id: &str,
        orig_path: &str,
        vault_path: &str,
        is_dir: bool,
        size_bytes: u64,
    ) -> VaultResult<i64> {
        let now = Utc::now();
        self.conn.execute(
            "INSERT INTO vault_items (session_id, rule_id, orig_path, vault_path, is_dir, size_bytes, moved_at, item_status)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'moving')",
            params![
                session_id,
                rule_id,
                orig_path,
                vault_path,
                if is_dir { 1i64 } else { 0i64 },
                size_bytes as i64,
                now.to_rfc3339(),
            ],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub(crate) fn mark_item_verified(&self, item_id: i64, size_bytes: u64) -> VaultResult<()> {
        self.conn.execute(
            "UPDATE vault_items SET size_bytes = ?1, item_status = 'verified'
             WHERE id = ?2 AND item_status = 'moving'",
            params![size_bytes as i64, item_id],
        )?;
        Ok(())
    }

    pub(crate) fn complete_item(&self, item_id: i64, size_bytes: u64) -> VaultResult<()> {
        let transaction = self.conn.unchecked_transaction()?;
        let updated = transaction.execute(
            "UPDATE vault_items SET size_bytes = ?1, item_status = 'quarantined'
             WHERE id = ?2 AND item_status IN ('moving', 'verified')",
            params![size_bytes as i64, item_id],
        )?;
        if updated != 0 {
            transaction.execute(
                "UPDATE vault_sessions
                 SET total_bytes = total_bytes + ?1, item_count = item_count + 1
                 WHERE session_id = (SELECT session_id FROM vault_items WHERE id = ?2)",
                params![size_bytes as i64, item_id],
            )?;
        }
        transaction.commit()?;
        Ok(())
    }

    pub(crate) fn stage_items_batch(
        &self,
        session_id: &str,
        items: &[(String, String, String, bool, u64)],
    ) -> VaultResult<Vec<i64>> {
        let now = Utc::now().to_rfc3339();
        let tx = self.conn.unchecked_transaction()?;
        let mut ids = Vec::with_capacity(items.len());
        {
            let mut stmt = tx.prepare_cached(
                "INSERT INTO vault_items (session_id, rule_id, orig_path, vault_path, is_dir, size_bytes, moved_at, item_status)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'moving')",
            )?;
            for (rule_id, orig_path, vault_path, is_dir, size_bytes) in items {
                stmt.execute(params![
                    session_id,
                    rule_id,
                    orig_path,
                    vault_path,
                    if *is_dir { 1i64 } else { 0i64 },
                    *size_bytes as i64,
                    &now,
                ])?;
                ids.push(tx.last_insert_rowid());
            }
        }
        tx.commit()?;
        Ok(ids)
    }

    pub(crate) fn complete_items_batch(
        &self,
        session_id: &str,
        completed: &[(i64, u64)],
        failed: &[i64],
    ) -> VaultResult<()> {
        if completed.is_empty() && failed.is_empty() {
            return Ok(());
        }
        let tx = self.conn.unchecked_transaction()?;
        let mut added_bytes = 0u64;
        let mut added_count = 0u64;
        if !completed.is_empty() {
            let mut stmt = tx.prepare_cached(
                "UPDATE vault_items SET size_bytes = ?1, item_status = 'quarantined'
                 WHERE id = ?2 AND item_status IN ('moving', 'verified')",
            )?;
            for &(item_id, size_bytes) in completed {
                let updated = stmt.execute(params![size_bytes as i64, item_id])?;
                if updated != 0 {
                    added_bytes = added_bytes.saturating_add(size_bytes);
                    added_count += 1;
                }
            }
        }
        if added_count > 0 {
            tx.execute(
                "UPDATE vault_sessions
                 SET total_bytes = total_bytes + ?1, item_count = item_count + ?2
                 WHERE session_id = ?3",
                params![added_bytes as i64, added_count as i64, session_id],
            )?;
        }
        if !failed.is_empty() {
            let mut stmt = tx.prepare_cached(
                "UPDATE vault_items SET item_status = 'move_failed' WHERE id = ?1",
            )?;
            for &item_id in failed {
                stmt.execute(params![item_id])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn interrupted_sessions(&self) -> VaultResult<Vec<String>> {
        let mut stmt = self.conn.prepare(
            "SELECT DISTINCT s.session_id FROM vault_sessions s JOIN vault_items i
               ON i.session_id = s.session_id
             WHERE s.status = 'active' AND i.item_status IN ('moving', 'verified')",
        )?;
        let rows = stmt.query_map([], |row| row.get(0))?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    pub fn list_sessions(&self) -> VaultResult<Vec<VaultSession>> {
        self.search_sessions("")
    }

    pub fn search_sessions(&self, original_path: &str) -> VaultResult<Vec<VaultSession>> {
        let query = original_path.trim().replace('/', "\\");
        let mut stmt = self.conn.prepare(
            "SELECT s.session_id, s.created_at, s.plan_hash, s.mode, s.vault_root, s.cooling_until,
               CASE WHEN s.status = 'active' THEN IFNULL(remaining.bytes, 0) ELSE s.total_bytes END,
               CASE WHEN s.status = 'active' THEN IFNULL(remaining.items, 0) ELSE s.item_count END,
               s.status
             FROM vault_sessions s
             LEFT JOIN (
               SELECT session_id, SUM(size_bytes) AS bytes, COUNT(*) AS items
               FROM vault_items WHERE item_status = 'quarantined' GROUP BY session_id
             ) remaining ON remaining.session_id = s.session_id
             WHERE ?1 = '' OR EXISTS (
               SELECT 1 FROM vault_items i WHERE i.session_id = s.session_id
                 AND instr(lower(i.orig_path), lower(?1)) > 0
             ) ORDER BY s.created_at DESC",
        )?;
        let rows = stmt.query_map([query], |r| {
            Ok(VaultSession {
                session_id: r.get(0)?,
                created_at: parse_dt(&r.get::<_, String>(1)?),
                plan_hash: r.get(2)?,
                mode: VaultMode::from_str(&r.get::<_, String>(3)?),
                vault_root: r.get(4)?,
                cooling_until: parse_dt(&r.get::<_, String>(5)?),
                total_bytes: r.get::<_, i64>(6)? as u64,
                item_count: r.get::<_, i64>(7)? as u64,
                status: VaultStatus::from_str(&r.get::<_, String>(8)?),
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn get_session(&self, session_id: &str) -> VaultResult<VaultSession> {
        let mut stmt = self.conn.prepare(
            "SELECT session_id, created_at, plan_hash, mode, vault_root, cooling_until, total_bytes, item_count, status
             FROM vault_sessions WHERE session_id = ?1",
        )?;
        let mut rows = stmt.query(params![session_id])?;
        if let Some(r) = rows.next()? {
            Ok(VaultSession {
                session_id: r.get(0)?,
                created_at: parse_dt(&r.get::<_, String>(1)?),
                plan_hash: r.get(2)?,
                mode: VaultMode::from_str(&r.get::<_, String>(3)?),
                vault_root: r.get(4)?,
                cooling_until: parse_dt(&r.get::<_, String>(5)?),
                total_bytes: r.get::<_, i64>(6)? as u64,
                item_count: r.get::<_, i64>(7)? as u64,
                status: VaultStatus::from_str(&r.get::<_, String>(8)?),
            })
        } else {
            Err(VaultError::SessionNotFound(session_id.to_string()))
        }
    }

    pub fn get_items(&self, session_id: &str) -> VaultResult<Vec<VaultItem>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, session_id, rule_id, orig_path, vault_path, is_dir, size_bytes, moved_at, item_status
             FROM vault_items WHERE session_id = ?1 ORDER BY id DESC",
        )?;
        let rows = stmt.query_map(params![session_id], |r| {
            Ok(VaultItem {
                id: r.get(0)?,
                session_id: r.get(1)?,
                rule_id: r.get(2)?,
                orig_path: r.get(3)?,
                vault_path: r.get(4)?,
                is_dir: r.get::<_, i64>(5)? != 0,
                size_bytes: r.get::<_, i64>(6)? as u64,
                moved_at: parse_dt(&r.get::<_, String>(7)?),
                item_status: r.get(8)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn set_session_status(&self, session_id: &str, status: VaultStatus) -> VaultResult<()> {
        self.conn.execute(
            "UPDATE vault_sessions SET status = ?1 WHERE session_id = ?2",
            params![status.as_str(), session_id],
        )?;
        Ok(())
    }

    pub fn set_item_status(&self, item_id: i64, status: &str) -> VaultResult<()> {
        self.conn.execute(
            "UPDATE vault_items SET item_status = ?1 WHERE id = ?2",
            params![status, item_id],
        )?;
        Ok(())
    }
}

fn parse_dt(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s)
        .map(|d| d.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now())
}
