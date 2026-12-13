use cleandisk_safety::MutationLockGuard;
use rusqlite::{params, Connection, OpenFlags};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

#[derive(Default)]
pub struct RetainedPaths {
    paths: Vec<String>,
    keys: Vec<String>,
    disabled_rules: BTreeSet<String>,
}

impl RetainedPaths {
    pub fn load(database: &Path) -> Result<Self, String> {
        if !database.try_exists().map_err(|err| err.to_string())? {
            return Ok(Self::default());
        }
        let connection = Connection::open_with_flags(database, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|err| err.to_string())?;
        load_paths(&connection).map_err(|err| err.to_string())
    }

    pub fn paths(&self) -> &[String] {
        &self.paths
    }

    pub fn rule_disabled(&self, rule_id: &str) -> bool {
        self.disabled_rules.contains(&rule_id.to_ascii_lowercase())
    }

    pub fn disabled_rule_ids(&self) -> impl Iterator<Item = &str> {
        self.disabled_rules.iter().map(String::as_str)
    }

    pub fn overlaps(&self, path: &Path) -> bool {
        let matches = |candidate: &Path| {
            let key = path_key(&candidate.to_string_lossy());
            self.keys.iter().any(|keep| overlaps_key(&key, keep))
        };
        matches(path)
            || (!self.keys.is_empty()
                && path
                    .canonicalize()
                    .is_ok_and(|canonical| matches(&canonical)))
    }
}

pub fn path_key(path: &str) -> String {
    let normalized = path.replace('/', "\\");
    let normal = normalized.strip_prefix(r"\\?\").unwrap_or(&normalized);
    let mut parts = Vec::new();
    for part in normal.split('\\') {
        match part {
            "" | "." => {}
            ".." if parts.len() > 1 => {
                parts.pop();
            }
            word => parts.push(word.trim_end_matches([' ', '.']).to_lowercase()),
        }
    }
    parts.join("\\")
}

pub fn overlaps_key(left: &str, right: &str) -> bool {
    let within = |path: &str, root: &str| {
        path == root
            || path
                .strip_prefix(root)
                .is_some_and(|suffix| suffix.starts_with('\\'))
    };
    !left.is_empty() && !right.is_empty() && (within(left, right) || within(right, left))
}

pub fn import_legacy_paths(database: &Path, paths: &[String]) -> Result<Vec<String>, String> {
    update(database, |transaction| {
        let imported: bool = transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM cleanup_preferences WHERE name = 'retained_paths_imported')",
            [],
            |row| row.get(0),
        )?;
        if !imported {
            for path in paths {
                transaction.execute(
                    "INSERT OR IGNORE INTO retained_paths (path_key, path) VALUES (?1, ?2)",
                    params![path_key(path), path],
                )?;
            }
            transaction.execute(
                "INSERT INTO cleanup_preferences (name) VALUES ('retained_paths_imported')",
                [],
            )?;
        }
        Ok(())
    }).map(|saved| saved.paths)
}

pub fn set_retained_path(database: &Path, path: &str, retain: bool) -> Result<Vec<String>, String> {
    if !Path::new(path).is_absolute() || path_key(path).is_empty() {
        return Err("A retained path must be an absolute path".into());
    }
    update(database, |transaction| {
        if retain {
            transaction.execute(
                "INSERT OR IGNORE INTO retained_paths (path_key, path) VALUES (?1, ?2)",
                params![path_key(path), path],
            )?;
        } else {
            transaction.execute(
                "DELETE FROM retained_paths WHERE path_key = ?1",
                [path_key(path)],
            )?;
        }
        Ok(())
    })
    .map(|saved| saved.paths)
}

pub fn set_rule_disabled(
    database: &Path,
    rule_id: &str,
    disabled: bool,
) -> Result<Vec<String>, String> {
    if rule_id.trim().is_empty() || rule_id.len() > 200 {
        return Err("Invalid cleanup rule ID".into());
    }
    let rule_id = rule_id.to_ascii_lowercase();
    update(database, |transaction| {
        if disabled {
            transaction.execute(
                "INSERT OR IGNORE INTO disabled_cleanup_rules (rule_id) VALUES (?1)",
                [&rule_id],
            )?;
        } else {
            transaction.execute(
                "DELETE FROM disabled_cleanup_rules WHERE rule_id = ?1",
                [&rule_id],
            )?;
        }
        Ok(())
    })
    .map(|saved| saved.disabled_rules.into_iter().collect())
}

fn load_paths(connection: &Connection) -> rusqlite::Result<RetainedPaths> {
    let exists: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = 'retained_paths')",
        [],
        |row| row.get(0),
    )?;
    if !exists {
        return Ok(RetainedPaths::default());
    }
    let mut statement = connection.prepare("SELECT path FROM retained_paths ORDER BY path_key")?;
    let paths: Vec<String> = statement
        .query_map([], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    let keys = paths
        .iter()
        .flat_map(|path| {
            let canonical: Option<PathBuf> = Path::new(path).canonicalize().ok();
            std::iter::once(path_key(path))
                .chain(canonical.map(|canonical| path_key(&canonical.to_string_lossy())))
        })
        .collect();
    let disabled_rules = if connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = 'disabled_cleanup_rules')",
        [],
        |row| row.get(0),
    )? {
        let mut statement = connection.prepare("SELECT rule_id FROM disabled_cleanup_rules")?;
        let rows = statement.query_map([], |row| row.get(0))?;
        rows.collect::<Result<_, _>>()?
    } else {
        BTreeSet::new()
    };
    Ok(RetainedPaths {
        paths,
        keys,
        disabled_rules,
    })
}

fn update(
    database: &Path,
    change: impl FnOnce(&rusqlite::Transaction<'_>) -> rusqlite::Result<()>,
) -> Result<RetainedPaths, String> {
    let _lock = MutationLockGuard::acquire("Local\\CleanDiskMutationLock")
        .map_err(|err| err.to_string())?;
    if let Some(parent) = database.parent() {
        std::fs::create_dir_all(parent).map_err(|err| err.to_string())?;
    }
    let mut connection = Connection::open(database).map_err(|err| err.to_string())?;
    let transaction = connection.transaction().map_err(|err| err.to_string())?;
    transaction.execute_batch(
        "CREATE TABLE IF NOT EXISTS retained_paths (path_key TEXT PRIMARY KEY, path TEXT NOT NULL);
         CREATE TABLE IF NOT EXISTS cleanup_preferences (name TEXT PRIMARY KEY);
         CREATE TABLE IF NOT EXISTS disabled_cleanup_rules (rule_id TEXT PRIMARY KEY);",
    ).map_err(|err| err.to_string())?;
    change(&transaction).map_err(|err| err.to_string())?;
    let saved = load_paths(&transaction).map_err(|err| err.to_string())?;
    transaction.commit().map_err(|err| err.to_string())?;
    Ok(saved)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retains_entire_subtree_without_matching_similar_folder_names() {
        let retained = path_key(r"C:\Work\Cache\Keep");
        assert!(overlaps_key(&path_key(r"\\?\C:\WORK\CACHE\"), &retained));
        assert!(overlaps_key(
            &path_key(r"c:/work/cache/keep/file.bin"),
            &retained
        ));
        assert!(!overlaps_key(&path_key(r"C:\Work\Cache\Keeper"), &retained));
    }
}
