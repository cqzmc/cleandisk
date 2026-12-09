use crate::executor::{execute_approved_plan, ExecutePlanRequest};
use chrono::{DateTime, Utc};
use cleandisk_core::{
    default_db_path, probe_user_and_programdata_reparse_edges, ReparseGraph, SnapshotStore,
};
use cleandisk_rules::{evaluate_rules_readonly_filtered, load_builtin_packs};
use cleandisk_safety::{AppProtector, CleanActionItem, CleanPlan, ProtectionVerdict};
use cleandisk_vault::VaultMode;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::process::Command;
use std::sync::atomic::AtomicBool;
use uuid::Uuid;

const GUARD_TASK_NAME: &str = "CleanDisk-TempGuard";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GuardRunItem {
    pub rule_id: String,
    pub path: String,
    pub deleted_files: usize,
    pub skipped_files: usize,
    pub freed_bytes: u64,
    #[serde(default)]
    pub quarantined_files: usize,
    #[serde(default)]
    pub quarantined_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GuardRunReport {
    pub ran_at: DateTime<Utc>,
    pub dry_run: bool,
    pub total_deleted_files: usize,
    pub total_skipped_files: usize,
    pub total_freed_bytes: u64,
    #[serde(default)]
    pub total_quarantined_files: usize,
    #[serde(default)]
    pub total_quarantined_bytes: u64,
    pub items: Vec<GuardRunItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GuardTaskStatus {
    pub task_name: String,
    pub installed: bool,
    pub state: String,
    pub last_run: Option<String>,
    pub next_run: Option<String>,
    pub recent_runs: Vec<GuardRunReport>,
}

/// Scheduled cleanup uses the same protected, journaled quarantine path as manual cleanup.
pub fn run_guard_cycle(dry_run: bool) -> Result<GuardRunReport, String> {
    let mut packs = load_builtin_packs().map_err(|e| e.to_string())?;
    let cfg = cleandisk_rules::loader::collect_protection_config(&packs);
    let protector = AppProtector::build(&cfg, true);
    for pack in &mut packs {
        pack.rules.retain(|rule| rule.guard_eligible);
    }
    let summary = evaluate_rules_readonly_filtered::<fn(cleandisk_rules::EvaluationProgress), _>(
        &packs,
        None,
        &AtomicBool::new(false),
        |path| {
            matches!(
                protector.check_path(path),
                ProtectionVerdict::Blocked { .. }
            )
        },
        None,
    );
    let mut report = GuardRunReport {
        ran_at: Utc::now(),
        dry_run,
        total_deleted_files: 0,
        total_skipped_files: 0,
        total_freed_bytes: 0,
        total_quarantined_files: 0,
        total_quarantined_bytes: 0,
        items: Vec::new(),
    };
    if summary.candidates.is_empty() {
        return Ok(report);
    }
    let database = default_db_path();
    let mut edges = probe_user_and_programdata_reparse_edges();
    if database.is_file() {
        edges.extend(
            SnapshotStore::open(&database)
                .and_then(|store| store.latest_drive_reparse_edges())
                .map_err(|e| e.to_string())?,
        );
    }
    let graph = ReparseGraph::from_edges(edges);
    for candidate in summary.candidates {
        let actions = candidate
            .matched_paths
            .iter()
            .enumerate()
            .map(|(index, path)| CleanActionItem {
                rule_id: candidate.rule_id.clone(),
                path: path.clone(),
                tier: candidate.tier,
                action: candidate.action,
                estimated_bytes: candidate
                    .matched_path_sizes
                    .get(index)
                    .copied()
                    .unwrap_or_default(),
                estimated_files: 0,
                need_admin: candidate.need_admin,
                min_age_minutes: candidate.min_age_minutes,
                min_age_days: candidate.min_age_days,
                exclude_patterns: candidate.exclude_patterns.clone(),
                required_closed_processes: candidate.required_closed_processes.clone(),
            })
            .collect();
        let plan = CleanPlan::build(Uuid::new_v4().to_string(), actions);
        let approval_hash = plan.approval_hash.clone();
        let result = execute_approved_plan(
            ExecutePlanRequest {
                plan,
                approval_hash,
                track_mode: VaultMode::SameVolume,
                cross_vault_drive: None,
                cooling_hours: Some(72),
                dry_run,
                run_post_health_check: false,
            },
            &graph,
            None,
            None,
        )?;
        report.total_quarantined_files += result.total_moved_items;
        report.total_quarantined_bytes += result.total_bytes_processed;
        report.total_skipped_files += result.total_skipped_items;
        report.items.push(GuardRunItem {
            rule_id: candidate.rule_id,
            path: candidate.matched_paths.join(" · "),
            deleted_files: 0,
            skipped_files: result.total_skipped_items,
            freed_bytes: 0,
            quarantined_files: result.total_moved_items,
            quarantined_bytes: result.total_bytes_processed,
        });
    }
    if !dry_run {
        save_guard_log(&database, &report).map_err(|e| e.to_string())?;
    }
    Ok(report)
}

/// Registers `\CleanDisk-TempGuard` via Windows Task Scheduler COM API (`Schedule.Service`),
/// which works reliably even on policy-restricted enterprise workstations where `schtasks` fails.
pub fn install_guard_task(cli_exe_path: &Path, interval_hours: u32) -> Result<String, String> {
    if !cli_exe_path.is_file() {
        return Err(format!(
            "CleanDisk CLI binary not found at {}",
            cli_exe_path.display()
        ));
    }
    let hours = interval_hours.clamp(1, 24);
    let exe_escaped = cli_exe_path.to_string_lossy().replace('\'', "''");

    let ps = format!(
        r#"
$svc = New-Object -ComObject Schedule.Service
$svc.Connect()
$root = $svc.GetFolder('\')
$def = $svc.NewTask(0)
$def.RegistrationInfo.Description = 'CleanDisk anti-recurrence temp/ETL log guard'
$def.Principal.LogonType = 3
$def.Settings.Enabled = $true
$def.Settings.DisallowStartIfOnBatteries = $false
$def.Settings.StopIfGoingOnBatteries = $false
$def.Settings.StartWhenAvailable = $true
$def.Settings.Hidden = $true
$def.Settings.ExecutionTimeLimit = 'PT30M'
$t1 = $def.Triggers.Create(1)
$t1.StartBoundary = (Get-Date).AddMinutes(2).ToString('yyyy-MM-ddTHH:mm:ss')
$t1.Repetition.Interval = 'PT{hours}H'
$t2 = $def.Triggers.Create(9)
$act = $def.Actions.Create(0)
$act.Path = '{exe_escaped}'
$act.Arguments = 'guard run'
$root.RegisterTaskDefinition('{GUARD_TASK_NAME}', $def, 6, $null, $null, 3) | Out-Null
Write-Output 'REGISTERED'
"#
    );

    let out = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-Command",
            &ps,
        ])
        .output()
        .map_err(|e| format!("Failed to invoke Task Scheduler COM helper: {e}"))?;

    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(format!(
        "Installed Task Scheduler guard '\\{GUARD_TASK_NAME}' (every {hours}h + at logon)"
    ))
}

pub fn uninstall_guard_task() -> Result<String, String> {
    let ps = format!(
        r#"
$svc = New-Object -ComObject Schedule.Service
$svc.Connect()
$root = $svc.GetFolder('\')
try {{ $root.DeleteTask('{GUARD_TASK_NAME}', 0); Write-Output 'DELETED' }} catch {{ Write-Output 'ABSENT' }}
"#
    );
    let out = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-Command",
            &ps,
        ])
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(format!("Removed scheduled task '\\{GUARD_TASK_NAME}'"))
}

pub fn get_guard_task_status() -> GuardTaskStatus {
    let ps = format!(
        r#"
$svc = New-Object -ComObject Schedule.Service
$svc.Connect()
$root = $svc.GetFolder('\')
try {{
  $t = $root.GetTask('{GUARD_TASK_NAME}')
  $obj = @{{
    installed = $true
    state = [string]$t.State
    last_run = $t.LastRunTime.ToString('o')
    next_run = $t.NextRunTime.ToString('o')
  }}
  $obj | ConvertTo-Json -Compress
}} catch {{
  '{{"installed":false,"state":"NotInstalled"}}'
}}
"#
    );

    let recent_runs = load_recent_guard_logs(&default_db_path(), 10).unwrap_or_default();
    let parsed = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-Command",
            &ps,
        ])
        .output()
        .ok()
        .and_then(|o| serde_json::from_slice::<serde_json::Value>(&o.stdout).ok());

    let installed = parsed
        .as_ref()
        .and_then(|v| v.get("installed").and_then(|b| b.as_bool()))
        .unwrap_or(false);
    let state = parsed
        .as_ref()
        .and_then(|v| v.get("state").and_then(|s| s.as_str()))
        .unwrap_or("NotInstalled")
        .to_string();
    let last_run = parsed
        .as_ref()
        .and_then(|v| v.get("last_run").and_then(|s| s.as_str()))
        .map(|s| s.to_string());
    let next_run = parsed
        .as_ref()
        .and_then(|v| v.get("next_run").and_then(|s| s.as_str()))
        .map(|s| s.to_string());

    GuardTaskStatus {
        task_name: GUARD_TASK_NAME.to_string(),
        installed,
        state,
        last_run,
        next_run,
        recent_runs,
    }
}

fn save_guard_log(db_path: &Path, report: &GuardRunReport) -> Result<(), rusqlite::Error> {
    if let Some(p) = db_path.parent() {
        let _ = std::fs::create_dir_all(p);
    }
    let conn = Connection::open(db_path)?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS guard_logs (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            ran_at TEXT NOT NULL,
            payload_json TEXT NOT NULL
        );",
    )?;
    let json = serde_json::to_string(report).unwrap_or_default();
    conn.execute(
        "INSERT INTO guard_logs (ran_at, payload_json) VALUES (?1, ?2)",
        params![report.ran_at.to_rfc3339(), json],
    )?;
    // Auto-prune to keep latest 30 guard logs
    conn.execute(
        "DELETE FROM guard_logs WHERE id NOT IN (SELECT id FROM guard_logs ORDER BY id DESC LIMIT 30)",
        [],
    )?;
    Ok(())
}

fn load_recent_guard_logs(
    db_path: &Path,
    limit: usize,
) -> Result<Vec<GuardRunReport>, rusqlite::Error> {
    if !db_path.exists() {
        return Ok(Vec::new());
    }
    let conn = Connection::open(db_path)?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS guard_logs (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            ran_at TEXT NOT NULL,
            payload_json TEXT NOT NULL
        );",
    )?;
    let mut stmt = conn.prepare("SELECT payload_json FROM guard_logs ORDER BY id DESC LIMIT ?1")?;
    let rows = stmt.query_map(params![limit as i64], |r| r.get::<_, String>(0))?;
    let mut out = Vec::new();
    for row in rows.flatten() {
        if let Ok(rep) = serde_json::from_str::<GuardRunReport>(&row) {
            out.push(rep);
        }
    }
    Ok(out)
}
