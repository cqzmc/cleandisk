use crate::model::{
    CoreResult, DirGrowthItem, DirNode, ReparseEdge, ScanSnapshot, SnapshotDiff, SnapshotSummary,
};
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

const SNAPSHOTS_PER_ROOT: i64 = 5;
const SNAPSHOT_HISTORY_BYTES: i64 = 128 * 1024 * 1024;

/// Resolves the default SQLite database path.
/// Supports portable mode when a `portable.flag` file sits beside the executable.
pub fn default_db_path() -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            if dir.join("portable.flag").exists() {
                return dir.join("data").join("state.db");
            }
        }
    }
    if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
        return PathBuf::from(local_app_data)
            .join("CleanDisk")
            .join("state.db");
    }
    PathBuf::from("data").join("state.db")
}

pub struct SnapshotStore {
    conn: Connection,
}

impl SnapshotStore {
    pub fn open(db_path: &Path) -> CoreResult<Self> {
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent).map_err(|source| crate::CoreError::Io {
                path: parent.to_string_lossy().to_string(),
                source,
            })?;
        }
        let conn = Connection::open(db_path)?;
        conn.execute_batch(
            "
            PRAGMA journal_mode = WAL;
            PRAGMA foreign_keys = ON;

            CREATE TABLE IF NOT EXISTS snapshots (
                id TEXT PRIMARY KEY,
                root_path TEXT NOT NULL,
                scanned_at TEXT NOT NULL,
                duration_ms INTEGER NOT NULL,
                volume_free_bytes INTEGER NOT NULL,
                volume_used_bytes INTEGER NOT NULL,
                measured_ondisk_bytes INTEGER NOT NULL,
                total_files INTEGER NOT NULL,
                payload_json TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_snapshots_root_time
                ON snapshots (root_path, scanned_at DESC);
            ",
        )?;
        Ok(Self { conn })
    }

    pub fn save_snapshot(&self, snapshot: &ScanSnapshot) -> CoreResult<()> {
        let json = serde_json::to_string(snapshot)?;
        let (free_b, used_b) = snapshot
            .volume
            .as_ref()
            .map(|v| (v.free_bytes, v.used_bytes))
            .unwrap_or((0, 0));

        let transaction = self.conn.unchecked_transaction()?;
        transaction.execute(
            "INSERT OR REPLACE INTO snapshots
             (id, root_path, scanned_at, duration_ms, volume_free_bytes, volume_used_bytes,
              measured_ondisk_bytes, total_files, payload_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                snapshot.id,
                snapshot.root_path.to_ascii_uppercase(),
                snapshot.scanned_at.to_rfc3339(),
                snapshot.duration_ms as i64,
                free_b as i64,
                used_b as i64,
                snapshot.accounting.measured_ondisk_bytes as i64,
                snapshot.total_files as i64,
                json,
            ],
        )?;
        // Save the latest drive snapshots used by the reparse graph even when
        // the budget for disposable history is exhausted.
        transaction.execute(
            "WITH ranked AS (
                SELECT id, ROW_NUMBER() OVER (
                  PARTITION BY rtrim(root_path, char(92)) ORDER BY scanned_at DESC, rowid DESC
                ) AS position FROM snapshots
             )
             DELETE FROM snapshots WHERE id IN (SELECT id FROM ranked WHERE position > ?1)",
            [SNAPSHOTS_PER_ROOT],
        )?;
        transaction.execute(
            "WITH ranked AS (
                SELECT id, root_path, scanned_at, rowid, LENGTH(CAST(payload_json AS BLOB)) AS bytes,
                  ROW_NUMBER() OVER (
                    PARTITION BY rtrim(root_path, char(92)) ORDER BY scanned_at DESC, rowid DESC
                  ) AS position
                FROM snapshots
             ), history AS (
                SELECT id, SUM(bytes) OVER (ORDER BY scanned_at DESC, rowid DESC) AS used
                FROM ranked WHERE position > 1 OR rtrim(root_path, char(92)) NOT GLOB '[A-Z]:'
             )
             DELETE FROM snapshots WHERE id IN (SELECT id FROM history WHERE used > ?1)",
            [SNAPSHOT_HISTORY_BYTES],
        )?;
        transaction.commit()?;
        Ok(())
    }

    pub fn list_summaries(&self, limit: usize) -> CoreResult<Vec<SnapshotSummary>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, root_path, scanned_at, duration_ms, volume_free_bytes,
                    volume_used_bytes, measured_ondisk_bytes, total_files
             FROM snapshots
             ORDER BY scanned_at DESC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], |r| {
            let scanned_raw: String = r.get(2)?;
            let scanned_at = DateTime::parse_from_rfc3339(&scanned_raw)
                .map(|d| d.with_timezone(&Utc))
                .unwrap_or_else(|_| Utc::now());
            Ok(SnapshotSummary {
                id: r.get(0)?,
                root_path: r.get(1)?,
                scanned_at,
                duration_ms: r.get::<_, i64>(3)? as u64,
                volume_free_bytes: r.get::<_, i64>(4)? as u64,
                volume_used_bytes: r.get::<_, i64>(5)? as u64,
                measured_ondisk_bytes: r.get::<_, i64>(6)? as u64,
                total_files: r.get::<_, i64>(7)? as u64,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn load_snapshot(&self, id: &str) -> CoreResult<Option<ScanSnapshot>> {
        let mut stmt = self
            .conn
            .prepare("SELECT payload_json FROM snapshots WHERE id = ?1")?;
        let mut rows = stmt.query(params![id])?;
        if let Some(row) = rows.next()? {
            let json: String = row.get(0)?;
            let snap: ScanSnapshot = serde_json::from_str(&json)?;
            Ok(Some(snap))
        } else {
            Ok(None)
        }
    }

    pub fn recent_ids_for_root(&self, root: &str, limit: usize) -> CoreResult<Vec<String>> {
        let root = root.trim().replace('/', "\\").to_ascii_uppercase();
        let mut stmt = self.conn.prepare(
            "SELECT id FROM snapshots WHERE root_path = ?1 OR root_path = ?2
             ORDER BY scanned_at DESC LIMIT ?3",
        )?;
        let rows = stmt.query_map(
            params![
                root.trim_end_matches('\\'),
                format!("{}\\", root.trim_end_matches('\\')),
                limit as i64
            ],
            |row| row.get(0),
        )?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    pub fn latest_drive_reparse_edges(&self) -> CoreResult<Vec<ReparseEdge>> {
        let mut stmt = self.conn.prepare(
            "SELECT json_extract(payload_json, '$.reparse_edges') FROM snapshots
             WHERE id IN (
               SELECT id FROM (
                 SELECT id, ROW_NUMBER() OVER (
                   PARTITION BY rtrim(root_path, char(92)) ORDER BY scanned_at DESC, rowid DESC
                 ) AS position FROM snapshots
                 WHERE rtrim(root_path, char(92)) GLOB '[A-Z]:'
               ) WHERE position = 1
             )",
        )?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        let mut edges = Vec::new();
        for row in rows {
            edges.extend(serde_json::from_str::<Vec<ReparseEdge>>(&row?)?);
        }
        Ok(edges)
    }

    pub fn diff_snapshots(
        &self,
        base_id: &str,
        current_id: &str,
        top_n: usize,
    ) -> CoreResult<Option<SnapshotDiff>> {
        let (Some(base), Some(curr)) = (
            self.load_snapshot(base_id)?,
            self.load_snapshot(current_id)?,
        ) else {
            return Ok(None);
        };
        Ok(Some(compute_diff(&base, &curr, top_n)))
    }
}

pub fn compute_diff(base: &ScanSnapshot, curr: &ScanSnapshot, top_n: usize) -> SnapshotDiff {
    let base_map: HashMap<String, &DirNode> = base
        .dirs
        .iter()
        .filter(|d| d.depth >= 1 && d.depth <= 3)
        .map(|d| (d.path.to_ascii_lowercase(), d))
        .collect();

    let curr_map: HashMap<String, &DirNode> = curr
        .dirs
        .iter()
        .filter(|d| d.depth >= 1 && d.depth <= 3)
        .map(|d| (d.path.to_ascii_lowercase(), d))
        .collect();

    let mut deltas: Vec<DirGrowthItem> = Vec::new();

    for (k, c_node) in &curr_map {
        let prev = base_map.get(k).map(|n| n.ondisk_bytes).unwrap_or(0);
        let delta = c_node.ondisk_bytes as i64 - prev as i64;
        if delta.abs() >= 1024 * 1024 {
            deltas.push(DirGrowthItem {
                path: c_node.path.clone(),
                previous_bytes: prev,
                current_bytes: c_node.ondisk_bytes,
                delta_bytes: delta,
                category_hint: c_node.category_hint,
                risk_hint: c_node.risk_hint,
            });
        }
    }

    for (k, b_node) in &base_map {
        if !curr_map.contains_key(k) && b_node.ondisk_bytes >= 1024 * 1024 {
            deltas.push(DirGrowthItem {
                path: b_node.path.clone(),
                previous_bytes: b_node.ondisk_bytes,
                current_bytes: 0,
                delta_bytes: -(b_node.ondisk_bytes as i64),
                category_hint: b_node.category_hint,
                risk_hint: b_node.risk_hint,
            });
        }
    }

    let mut growers: Vec<DirGrowthItem> = deltas
        .iter()
        .filter(|d| d.delta_bytes > 0)
        .cloned()
        .collect();
    growers.sort_by_key(|item| std::cmp::Reverse(item.delta_bytes));
    growers.truncate(top_n);

    let mut shrinkers: Vec<DirGrowthItem> =
        deltas.into_iter().filter(|d| d.delta_bytes < 0).collect();
    shrinkers.sort_by_key(|a| a.delta_bytes);
    shrinkers.truncate(top_n);

    let base_free = base.volume.as_ref().map(|v| v.free_bytes).unwrap_or(0) as i64;
    let curr_free = curr.volume.as_ref().map(|v| v.free_bytes).unwrap_or(0) as i64;

    SnapshotDiff {
        base_snapshot_id: base.id.clone(),
        current_snapshot_id: curr.id.clone(),
        base_scanned_at: base.scanned_at,
        current_scanned_at: curr.scanned_at,
        free_space_delta_bytes: curr_free - base_free,
        measured_ondisk_delta_bytes: curr.accounting.measured_ondisk_bytes as i64
            - base.accounting.measured_ondisk_bytes as i64,
        top_growers: growers,
        top_shrinkers: shrinkers,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn per_drive_history_uses_only_matching_roots() {
        let store = SnapshotStore {
            conn: Connection::open_in_memory().unwrap(),
        };
        store.conn.execute_batch(
            r#"CREATE TABLE snapshots (id TEXT, root_path TEXT, scanned_at TEXT, payload_json TEXT);
             INSERT INTO snapshots VALUES ('c-old', 'C:\', '2026-10-01', 'IGNORED');
             INSERT INTO snapshots VALUES ('c-new', 'C:', '2026-10-02', '{"reparse_edges":[]}');
             INSERT INTO snapshots VALUES ('folder', 'C:\Docs', '2026-10-03', 'IGNORED');
             INSERT INTO snapshots VALUES ('d-new', 'D:\', '2026-10-04', '{"reparse_edges":[]}');"#
        ).unwrap();
        assert_eq!(
            store.recent_ids_for_root("c:/", 2).unwrap(),
            ["c-new", "c-old"]
        );
        assert_eq!(store.recent_ids_for_root(r"D:\", 2).unwrap(), ["d-new"]);
        assert!(store.recent_ids_for_root(r"E:\", 2).unwrap().is_empty());
        assert!(store.latest_drive_reparse_edges().unwrap().is_empty());
    }
}
