use crate::model::{
    CoreResult, DirGrowthItem, DirNode, ReparseEdge, ScanSnapshot, SnapshotDiff, SnapshotSummary,
};
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

const SNAPSHOTS_PER_ROOT: i64 = 10;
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

            CREATE TABLE IF NOT EXISTS safety_edges (root TEXT PRIMARY KEY, edges TEXT NOT NULL);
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
        if snapshot.root_path.trim_end_matches('\\').len() == 2 {
            transaction.execute(
                "DELETE FROM safety_edges WHERE root=?1",
                [snapshot
                    .root_path
                    .trim_end_matches('\\')
                    .to_ascii_uppercase()],
            )?;
        }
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
        if self.conn.table_exists(None, "safety_edges")? {
            let mut fallback = self.conn.prepare("SELECT edges FROM safety_edges")?;
            for row in fallback.query_map([], |row| row.get::<_, String>(0))? {
                edges.extend(serde_json::from_str::<Vec<ReparseEdge>>(&row?)?);
            }
        }
        Ok(edges)
    }

    /// Only discard analysis. Keep junction protection even before the next full scan.
    pub fn clear_analysis(&self) -> CoreResult<()> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute_batch("INSERT OR REPLACE INTO safety_edges (root, edges)
            SELECT root, json_extract(payload_json, '$.reparse_edges') FROM (
                SELECT rtrim(root_path,char(92)) AS root, payload_json,
                ROW_NUMBER() OVER (PARTITION BY rtrim(root_path,char(92)) ORDER BY scanned_at DESC, rowid DESC) AS pos
                FROM snapshots WHERE rtrim(root_path,char(92)) GLOB '[A-Z]:'
            ) WHERE pos=1;
            DELETE FROM snapshots;")?;
        tx.commit()?;
        Ok(())
    }

    pub fn recent_diff(&self, root: &str, top_n: usize) -> CoreResult<Option<SnapshotDiff>> {
        let ids = self.recent_ids_for_root(root, SNAPSHOTS_PER_ROOT as usize)?;
        let Some(first) = ids.first() else {
            return Ok(None);
        };
        let Some(curr) = self.load_snapshot(first)? else {
            return Ok(None);
        };
        if curr.comparison_scope.is_none() {
            return Ok(None);
        }
        let mut previous = None;
        for id in ids.iter().skip(1) {
            let Some(base) = self.load_snapshot(id)? else {
                continue;
            };
            if !comparable(&base, &curr) {
                continue;
            }
            let days = (curr.scanned_at - base.scanned_at).num_days();
            if days == 7 {
                return Ok(Some(compute_diff(&base, &curr, top_n)));
            }
            if previous.is_none() {
                previous = Some(compute_diff(&base, &curr, top_n));
            }
            if days > 7 {
                break;
            }
        }
        Ok(previous)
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
        Ok(comparable(&base, &curr).then(|| compute_diff(&base, &curr, top_n)))
    }
}

fn comparable(base: &ScanSnapshot, curr: &ScanSnapshot) -> bool {
    base.comparison_scope.is_some()
        && base.comparison_scope == curr.comparison_scope
        && base
            .root_path
            .trim_end_matches('\\')
            .eq_ignore_ascii_case(curr.root_path.trim_end_matches('\\'))
        && base.accounting.is_elevated == curr.accounting.is_elevated
        && base.scanned_at < curr.scanned_at
}

pub fn compute_diff(base: &ScanSnapshot, curr: &ScanSnapshot, top_n: usize) -> SnapshotDiff {
    let denied: std::collections::HashSet<_> = base
        .dirs
        .iter()
        .chain(&curr.dirs)
        .filter(|n| n.access_denied)
        .map(|n| std::path::PathBuf::from(n.path.to_lowercase()))
        .collect();
    let incomplete: std::collections::HashSet<_> =
        denied.iter().flat_map(|d| d.ancestors()).collect();
    let visible = |n: &&DirNode| {
        if n.depth == 0 || n.depth > 3 || n.is_reparse_point {
            return false;
        }
        let path = n.path.to_lowercase();
        !incomplete.contains(Path::new(&path))
            && !Path::new(&path).ancestors().any(|p| denied.contains(p))
    };
    let base_map: HashMap<String, &DirNode> = base
        .dirs
        .iter()
        .filter(visible)
        .map(|d| (d.path.to_ascii_lowercase(), d))
        .collect();

    let curr_map: HashMap<String, &DirNode> = curr
        .dirs
        .iter()
        .filter(visible)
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

    // Show the most specific changes. Leave parent-only differences in the residual.
    let parents: std::collections::HashSet<_> = deltas
        .iter()
        .flat_map(|d| {
            Path::new(&d.path)
                .ancestors()
                .skip(1)
                .map(|p| p.to_string_lossy().to_lowercase())
        })
        .collect();
    deltas.retain(|d| !parents.contains(&d.path.to_lowercase()));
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

    let measured =
        curr.accounting.measured_ondisk_bytes as i64 - base.accounting.measured_ondisk_bytes as i64;
    let listed = growers
        .iter()
        .chain(&shrinkers)
        .map(|d| d.delta_bytes)
        .sum::<i64>();
    SnapshotDiff {
        base_snapshot_id: base.id.clone(),
        current_snapshot_id: curr.id.clone(),
        base_scanned_at: base.scanned_at,
        current_scanned_at: curr.scanned_at,
        free_space_delta_bytes: curr_free - base_free,
        inaccessible_dirs: base.accounting.inaccessible_dirs + curr.accounting.inaccessible_dirs,
        unattributed_bytes: measured - listed,
        measured_ondisk_delta_bytes: measured,
        top_growers: growers,
        top_shrinkers: shrinkers,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    #[ignore = "Local timing sample with 1024 temporary files"]
    fn scan_timing_sample() {
        use crate::{scan_path, ScanOptions};
        use std::sync::{
            atomic::{AtomicBool, Ordering},
            Arc, OnceLock,
        };
        use std::time::Instant;
        let root = std::env::temp_dir().join(format!("cd-timing-{}", uuid::Uuid::new_v4()));
        for i in 0..32 {
            let folder = root.join(i.to_string());
            std::fs::create_dir_all(&folder).unwrap();
            for j in 0..32 {
                std::fs::write(folder.join(format!("{j}.bin")), [17; 4096]).unwrap();
            }
        }
        let read = |dir: &Path, stop: bool| {
            let started = Instant::now();
            let first = Arc::new(OnceLock::new());
            let event = first.clone();
            let cancel = Arc::new(AtomicBool::new(false));
            let signal = cancel.clone();
            let result = scan_path(
                ScanOptions {
                    root_path: dir.display().to_string(),
                    ..Default::default()
                },
                cancel,
                Some(Arc::new(move |p| {
                    if !p.preview.folders.is_empty() || !p.preview.files.is_empty() {
                        event.get_or_init(|| started.elapsed());
                        if stop {
                            signal.store(true, Ordering::Release);
                        }
                    }
                })),
            );
            let total = started.elapsed();
            println!(
                "first={:?} total={total:?} cancel_latency={:?}",
                first.get(),
                first.get().filter(|_| stop).map(|elapsed| total - *elapsed)
            );
            result
        };
        let first = read(&root, false).unwrap();
        let repeat = read(&root, false).unwrap();
        assert_eq!(first.total_files, 1024);
        assert_eq!(
            first.accounting.measured_ondisk_bytes,
            repeat.accounting.measured_ondisk_bytes
        );
        assert!(matches!(
            read(&root, true),
            Err(crate::CoreError::Cancelled)
        ));
        let changed = root.join("2");
        std::fs::write(changed.join("new.bin"), [1; 8192]).unwrap();
        let scoped = read(&changed, false).unwrap();
        let full = read(&root, false).unwrap();
        let node = full
            .dirs
            .iter()
            .find(|d| Path::new(&d.path) == changed)
            .unwrap();
        assert_eq!(scoped.accounting.measured_ondisk_bytes, node.ondisk_bytes);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    #[cfg(windows)]
    fn same_scope_diff_is_disjoint_and_clear_retains_protection() {
        use crate::{scan_path, ScanOptions};
        use std::sync::{atomic::AtomicBool, Arc};
        let sandbox = std::env::temp_dir().join(format!("cd-history-{}", uuid::Uuid::new_v4()));
        let root = sandbox.join("sample");
        let nested = root.join("Parent").join("Child");
        std::fs::create_dir_all(&nested).unwrap();
        let store = SnapshotStore::open(&sandbox.join("history.sqlite")).unwrap();
        let opts = ScanOptions {
            root_path: root.to_string_lossy().into_owned(),
            ..Default::default()
        };
        let read = |cancelled| scan_path(opts.clone(), Arc::new(AtomicBool::new(cancelled)), None);
        assert!(read(true).is_err());
        let mut a = read(false).unwrap();
        assert!(a.comparison_scope.is_some());
        a.scanned_at -= chrono::Duration::days(7);
        store.save_snapshot(&a).unwrap();
        assert!(store.recent_diff(&a.root_path, 20).unwrap().is_none());
        std::fs::write(nested.join("synthetic.bin"), vec![1; 2 << 20]).unwrap();
        let b = read(false).unwrap();
        store.save_snapshot(&b).unwrap();
        let mut other = b.clone();
        other.scanned_at += chrono::Duration::seconds(1);
        other.id = "other".into();
        other.root_path = "D:\\".into();
        store.save_snapshot(&other).unwrap();
        assert!(store
            .diff_snapshots(&a.id, &other.id, 20)
            .unwrap()
            .is_none());
        let diff = store.recent_diff(&b.root_path, 20).unwrap().unwrap();
        assert_eq!(diff.base_snapshot_id, a.id);
        assert_eq!(diff.top_growers.len(), 1);
        let mut unread = b.clone();
        unread
            .dirs
            .iter_mut()
            .find(|dir| dir.path == diff.top_growers[0].path)
            .unwrap()
            .access_denied = true;
        let uncertain = compute_diff(&a, &unread, 20);
        assert!(uncertain.top_growers.is_empty());
        assert_eq!(
            uncertain.unattributed_bytes,
            uncertain.measured_ondisk_delta_bytes
        );
        std::fs::rename(nested.join("synthetic.bin"), nested.join("revised.bin")).unwrap();
        let renamed = read(false).unwrap();
        let after_rename = compute_diff(&b, &renamed, 20);
        assert!(after_rename.top_growers.is_empty() && after_rename.top_shrinkers.is_empty());
        assert_eq!(
            diff.top_growers[0].delta_bytes + diff.unattributed_bytes,
            diff.measured_ondisk_delta_bytes
        );
        other.root_path = b.root_path.clone();
        other.accounting.is_elevated = !a.accounting.is_elevated;
        assert!(!comparable(&a, &other));
        other.accounting.is_elevated = a.accounting.is_elevated;
        other.comparison_scope = Some("different volume".into());
        assert!(!comparable(&a, &other));
        store
            .conn
            .execute_batch("CREATE TABLE vault_items(id INT); INSERT INTO vault_items VALUES (1);")
            .unwrap();
        store.clear_analysis().unwrap();
        assert!(store.list_summaries(10).unwrap().is_empty());
        assert_eq!(
            store
                .conn
                .query_row("SELECT COUNT(*) FROM safety_edges", [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            1
        );
        assert_eq!(
            store
                .conn
                .query_row("SELECT COUNT(*) FROM vault_items", [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            1
        );
        drop(store);
        std::fs::remove_dir_all(sandbox).unwrap();
    }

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
