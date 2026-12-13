use crate::executor::{execute_approved_plan, ExecutePlanRequest};
use chrono::{DateTime, Utc};
use cleandisk_core::{
    default_db_path, probe_user_and_programdata_reparse_edges, ReparseGraph, SnapshotStore,
};
use cleandisk_rules::{evaluate_rules_readonly_filtered, load_builtin_packs};
use cleandisk_safety::{
    AppProtector, CleanActionItem, CleanPlan, MutationLockGuard, ProtectionVerdict,
};
use cleandisk_vault::{VaultMode, VaultStore};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::process::Command;
use std::sync::atomic::AtomicBool;
use uuid::Uuid;

const GUARD_TASK_NAME: &str = "CleanDisk-Maintenance";
const LEGACY_TASK_NAME: &str = "CleanDisk-TempGuard";
const GIB: u64 = 1024 * 1024 * 1024;
const LOW_SPACE_THRESHOLD: u64 = 10 * GIB;
const LOW_PERCENT_MAX: u64 = 30 * GIB;
const ETL_RULE_ID: &str = "win-wslg-rdclient-etl";
const ISOLATION_BATCH_LIMIT: u64 = GIB / 4;
const ISOLATION_TOTAL_LIMIT: u64 = GIB;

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
    #[serde(default)]
    pub checked_candidates: Option<usize>,
    #[serde(default)]
    pub checked_bytes: Option<u64>,
    #[serde(default)]
    pub skipped_reason: Option<String>,
    #[serde(default)]
    pub isolation_preview: bool,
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
    pub enabled: Option<bool>,
    pub last_result: Option<i64>,
    pub error: Option<String>,
    pub paused_until: Option<DateTime<Utc>>,
    pub low_space_only: bool,
    pub automatic_isolation: bool,
    pub legacy_can_pause: bool,
    pub legacy_paused: bool,
    pub legacy_active: bool,
    pub state: String,
    pub last_run: Option<String>,
    pub next_run: Option<String>,
    pub recent_runs: Vec<GuardRunReport>,
}

/// Scheduled cleanup uses the same protected, journaled quarantine path as manual cleanup.
pub fn run_guard_cycle(dry_run: bool) -> Result<GuardRunReport, String> {
    let database = default_db_path();
    let retained = crate::retained::RetainedPaths::load(&database)?;
    let mut packs = load_builtin_packs().map_err(|e| e.to_string())?;
    let cfg = cleandisk_rules::loader::collect_protection_config(&packs);
    let protector = AppProtector::build(&cfg, true);
    for pack in &mut packs {
        pack.rules.retain(|rule| {
            rule.guard_eligible
                && !retained.rule_disabled(&rule.id)
                && rule.id == ETL_RULE_ID
                && rule.paths == [r"%LOCALAPPDATA%\Temp\DiagOutputDir\*.etl"]
                && rule.min_age_minutes.is_some_and(|minutes| minutes >= 30)
        });
    }
    let summary = evaluate_rules_readonly_filtered::<fn(cleandisk_rules::EvaluationProgress), _>(
        &packs,
        None,
        &AtomicBool::new(false),
        |path| {
            retained.overlaps(Path::new(path))
                || matches!(
                    protector.check_path(path),
                    ProtectionVerdict::Blocked { .. }
                )
        },
        None,
    );
    let mut report = GuardRunReport {
        ran_at: Utc::now(),
        dry_run,
        checked_candidates: None,
        checked_bytes: None,
        skipped_reason: None,
        isolation_preview: dry_run,
        total_deleted_files: 0,
        total_skipped_files: 0,
        total_freed_bytes: 0,
        total_quarantined_files: 0,
        total_quarantined_bytes: 0,
        items: Vec::new(),
    };
    if summary.candidates.is_empty() {
        save_guard_log(&database, &report).map_err(|err| err.to_string())?;
        return Ok(report);
    }
    let _mutation_lock = if dry_run {
        None
    } else {
        match MutationLockGuard::acquire("Local\\CleanDiskMutationLock") {
            Ok(lock) => Some(lock),
            Err(_) => {
                report.skipped_reason = Some("busy".into());
                save_guard_log(&database, &report).map_err(|err| err.to_string())?;
                return Ok(report);
            }
        }
    };
    if !dry_run && maintenance_pause(&database)?.is_some() {
        report.skipped_reason = Some("paused".into());
        save_guard_log(&database, &report).map_err(|err| err.to_string())?;
        return Ok(report);
    }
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
        let mut request = ExecutePlanRequest {
            expected_preflight: None,
            plan,
            approval_hash,
            track_mode: VaultMode::SameVolume,
            cross_vault_drive: None,
            cooling_hours: Some(72),
            dry_run: true,
            run_post_health_check: false,
        };
        let preview = execute_approved_plan(request.clone(), &graph, None, None)?;
        if preview.total_bytes_processed > ISOLATION_BATCH_LIMIT {
            report.skipped_reason = Some("batch_limit".into());
            break;
        }
        let result = if dry_run || preview.total_moved_items == 0 {
            preview
        } else {
            if cleandisk_core::is_elevated() {
                report.skipped_reason = Some("elevated".into());
                break;
            }
            let root = candidate
                .matched_paths
                .first()
                .and_then(|p| cleandisk_core::volume::normalize_drive_root(p));
            let drive = root.as_deref().and_then(cleandisk_core::probe_volume_info);
            if drive.is_none_or(|drive| low_space(drive.free_bytes, drive.total_bytes)) {
                report.skipped_reason = Some("low_space_or_unavailable".into());
                break;
            }
            let store = VaultStore::open(&database).map_err(|err| err.to_string())?;
            let active_bytes = store
                .active_bytes_for_rule(ETL_RULE_ID)
                .map_err(|err| err.to_string())?;
            if active_bytes.saturating_add(preview.total_bytes_processed) > ISOLATION_TOTAL_LIMIT {
                report.skipped_reason = Some("vault_limit".into());
                break;
            }
            drop(store);
            request.expected_preflight = preview.preflight_token;
            request.dry_run = false;
            execute_approved_plan(request, &graph, None, None)?
        };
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
    save_guard_log(&database, &report).map_err(|e| e.to_string())?;
    Ok(report)
}

const READ_ONLY_ARGUMENTS: &str = "guard check";
const LOW_SPACE_ARGUMENTS: &str = "guard check --low-space";
const ETL_V1_ARGUMENTS: &str = "guard check --isolate-etl-v1";
const GUARD_TASK_MARKER: &str = "CleanDisk read-only space check";

/// Prefer the packaged CLI beside the GUI. Development CLIs are resolved by the caller.
pub fn packaged_guard_cli() -> Option<std::path::PathBuf> {
    let executable = std::env::current_exe().ok()?;
    let filename = executable.file_name()?.to_str()?;
    if filename == "cleandisk.exe" {
        return Some(executable);
    }
    let cli = executable.parent()?.join("cleandisk-cli.exe");
    cli.is_file().then_some(cli)
}

pub fn run_scheduled_check(low_space_only: bool) -> Result<GuardRunReport, String> {
    run_readonly_check(true, low_space_only)
}

pub fn run_scheduled_isolation() -> Result<GuardRunReport, String> {
    let status = get_guard_task_status();
    if status.state != "Managed"
        || status.enabled != Some(true)
        || !status.automatic_isolation
        || status.legacy_active
    {
        return Err(
            "An authorized ETL schedule could not be confirmed. No files were moved.".into(),
        );
    }
    run_guard_cycle(false)
}

pub fn run_readonly_check(
    respect_pause: bool,
    low_space_only: bool,
) -> Result<GuardRunReport, String> {
    let database = default_db_path();
    let mut report = GuardRunReport {
        ran_at: Utc::now(),
        dry_run: true,
        checked_candidates: None,
        checked_bytes: None,
        skipped_reason: None,
        isolation_preview: false,
        total_deleted_files: 0,
        total_skipped_files: 0,
        total_freed_bytes: 0,
        total_quarantined_files: 0,
        total_quarantined_bytes: 0,
        items: Vec::new(),
    };
    if respect_pause && maintenance_pause(&database)?.is_some_and(|until| until > report.ran_at) {
        report.skipped_reason = Some("paused".into());
        save_guard_log(&database, &report).map_err(|err| err.to_string())?;
        return Ok(report);
    }
    let volume = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
    if low_space_only {
        let root = cleandisk_core::volume::normalize_drive_root(&volume);
        let drive = root.as_deref().and_then(cleandisk_core::probe_volume_info);
        report.skipped_reason = match drive {
            None => Some("volume_unavailable".into()),
            Some(drive) if !low_space(drive.free_bytes, drive.total_bytes) => {
                Some("space_sufficient".into())
            }
            Some(_) => None,
        };
        if report.skipped_reason.is_some() {
            save_guard_log(&database, &report).map_err(|err| err.to_string())?;
            return Ok(report);
        }
    }
    let retained = crate::retained::RetainedPaths::load(&database)?;
    let mut packs = load_builtin_packs().map_err(|err| err.to_string())?;
    let config = cleandisk_rules::loader::collect_protection_config(&packs);
    let protector = AppProtector::build(&config, true);
    cleandisk_rules::retain_quick_rules(&mut packs);
    for pack in &mut packs {
        pack.rules.retain(|rule| !retained.rule_disabled(&rule.id));
    }
    let summary = evaluate_rules_readonly_filtered::<fn(cleandisk_rules::EvaluationProgress), _>(
        &packs,
        Some(&volume),
        &AtomicBool::new(false),
        |path| {
            retained.overlaps(Path::new(path))
                || matches!(
                    protector.check_path(path),
                    ProtectionVerdict::Blocked { .. }
                )
        },
        None,
    );
    report.checked_candidates = Some(summary.candidates.len());
    report.checked_bytes = Some(
        summary
            .candidates
            .iter()
            .map(|item| item.eligible_bytes)
            .sum(),
    );
    save_guard_log(&database, &report).map_err(|err| err.to_string())?;
    Ok(report)
}

fn low_space(free: u64, total: u64) -> bool {
    free < LOW_SPACE_THRESHOLD
        || (free < LOW_PERCENT_MAX && u128::from(free) * 20 < u128::from(total))
}

#[cfg(test)]
#[test]
fn low_space_threshold_uses_both_free_bytes_and_fraction() {
    assert!(low_space(9 * GIB, 120 * GIB));
    assert!(!low_space(10 * GIB, 200 * GIB));
    assert!(low_space(19 * GIB, 400 * GIB));
    assert!(!low_space(30 * GIB, 800 * GIB));
}

pub fn set_maintenance_pause(paused: bool) -> Result<(), String> {
    let database = default_db_path();
    if let Some(parent) = database.parent() {
        std::fs::create_dir_all(parent).map_err(|err| err.to_string())?;
    }
    let connection = Connection::open(database).map_err(|err| err.to_string())?;
    connection.execute_batch(
        "CREATE TABLE IF NOT EXISTS maintenance_pause (id INTEGER PRIMARY KEY CHECK(id = 1), until_utc INTEGER NOT NULL);",
    ).map_err(|err| err.to_string())?;
    if paused {
        let until = (Utc::now() + chrono::Duration::days(7)).timestamp();
        connection.execute(
            "INSERT OR REPLACE INTO maintenance_pause VALUES (1, ?1)",
            [until],
        )
    } else {
        connection.execute("DELETE FROM maintenance_pause WHERE id = 1", [])
    }
    .map_err(|err| err.to_string())?;
    Ok(())
}

fn maintenance_pause(database: &Path) -> Result<Option<DateTime<Utc>>, String> {
    if !database.try_exists().map_err(|err| err.to_string())? {
        return Ok(None);
    }
    let connection =
        Connection::open_with_flags(database, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|err| err.to_string())?;
    let exists: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = 'maintenance_pause')",
        [],
        |row| row.get(0),
    ).map_err(|err| err.to_string())?;
    if !exists {
        return Ok(None);
    }
    let until: Option<i64> = connection
        .query_row(
            "SELECT MAX(until_utc) FROM maintenance_pause WHERE id = 1",
            [],
            |row| row.get(0),
        )
        .map_err(|err| err.to_string())?;
    Ok(until
        .and_then(|timestamp| DateTime::from_timestamp(timestamp, 0))
        .filter(|until| *until > Utc::now()))
}

fn task_scheduler_script(body: &str) -> Result<String, String> {
    task_scheduler_script_at("\\", body)
}

fn task_scheduler_script_at(folder: &str, body: &str) -> Result<String, String> {
    let script = format!(
        r#"
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
$svc = New-Object -ComObject Schedule.Service
$svc.Connect()
$root = $svc.GetFolder('{folder}')
$sid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
function Find-CleanDiskTask($name) {{
  try {{ return $root.GetTask($name) }} catch {{
  $errorEntry = $_.Exception
  while ($errorEntry.InnerException) {{ $errorEntry = $errorEntry.InnerException }}
  if ($errorEntry.HResult -ne -2147024894) {{ throw }}
  }}
}}
function Get-PrincipalSid($task) {{
  $user = $task.Definition.Principal.UserId
  if ($user -like 'S-1-*') {{ return $user }}
  try {{ return [Security.Principal.NTAccount]::new($user).Translate([Security.Principal.SecurityIdentifier]).Value }}
  catch {{ return '' }}
}}
$t = Find-CleanDiskTask '{GUARD_TASK_NAME}'
$legacy = Find-CleanDiskTask '{LEGACY_TASK_NAME}'
$knownLegacy = $false
if ($null -ne $legacy -and $legacy.Definition.Actions.Count -eq 1 -and (Get-PrincipalSid $legacy) -eq $sid) {{
  $oldAction = $legacy.Definition.Actions.Item(1)
  $shellName = [IO.Path]::GetFileNameWithoutExtension($oldAction.Path)
  if ($oldAction.Type -eq 0 -and $shellName -in 'powershell','pwsh' -and
    $oldAction.Arguments -match '(?i)(?:^|\s)-File\s+(?:"([^"]+)"|(\S+))') {{
    $scriptPath = if ($Matches[1]) {{ $Matches[1] }} else {{ $Matches[2] }}
    $knownLegacy = [IO.Path]::GetFileName($scriptPath) -eq 'Guard-TempCleanup.ps1'
  }}
}}
{body}
"#
    );
    run_task_scheduler_script(&script)
}

fn run_task_scheduler_script(script: &str) -> Result<String, String> {
    let output = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-Command",
            script,
        ])
        .output()
        .map_err(|err| err.to_string())?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_owned());
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn path_for_powershell(path: &Path) -> String {
    path.to_string_lossy().replace('\'', "''")
}

pub fn install_guard_task(
    cli_exe_path: &Path,
    interval_hours: u32,
    low_space_only: bool,
    automatic_isolation: bool,
) -> Result<String, String> {
    install_guard_task_at(
        cli_exe_path,
        interval_hours,
        low_space_only,
        automatic_isolation,
        "\\",
    )
}

fn install_guard_task_at(
    cli_exe_path: &Path,
    interval_hours: u32,
    low_space_only: bool,
    automatic_isolation: bool,
    folder: &str,
) -> Result<String, String> {
    if !cli_exe_path.is_file() || !cli_exe_path.is_absolute() {
        return Err("The packaged CleanDisk CLI is unavailable".into());
    }
    if low_space_only && automatic_isolation {
        return Err(
            "Low-space checks can only read. Choose a daily or weekly schedule for ETL quarantine."
                .into(),
        );
    }
    if automatic_isolation {
        let cutoff = Utc::now() - chrono::Duration::hours(24);
        let logs = load_recent_guard_logs(&default_db_path(), 30).map_err(|err| err.to_string())?;
        if !logs.iter().any(|report| {
            report.isolation_preview && report.ran_at >= cutoff && report.skipped_reason.is_none()
        }) {
            return Err("Preview the ETL quarantine before enabling the schedule.".into());
        }
    }
    let interval_hours = if low_space_only {
        24
    } else {
        interval_hours.clamp(1, 24 * 7)
    };
    let arguments = if automatic_isolation {
        ETL_V1_ARGUMENTS
    } else if low_space_only {
        LOW_SPACE_ARGUMENTS
    } else {
        READ_ONLY_ARGUMENTS
    };
    let interval = if interval_hours.is_multiple_of(24) {
        format!("P{}D", interval_hours / 24)
    } else {
        format!("PT{interval_hours}H")
    };
    let executable = path_for_powershell(cli_exe_path);
    task_scheduler_script_at(
        folder,
        &format!(
            r#"
if ($null -ne $t) {{ throw 'An existing CleanDisk task must be reviewed before registration.' }}
if ($null -ne $legacy -and ($legacy.Enabled -or $legacy.State -in 2, 4)) {{
  throw 'Pause the legacy task and wait for it to finish before creating a schedule.'
}}
$def = $svc.NewTask(0)
$def.RegistrationInfo.Description = '{GUARD_TASK_MARKER}'
$def.Principal.UserId = $sid
$def.Principal.LogonType = 3
$def.Principal.RunLevel = 0
$def.Settings.Enabled = $true
$def.Settings.DisallowStartIfOnBatteries = $true
$def.Settings.StopIfGoingOnBatteries = $true
$def.Settings.RunOnlyIfIdle = $true
$def.Settings.StartWhenAvailable = $true
$def.Settings.MultipleInstances = 2
$def.Settings.ExecutionTimeLimit = 'PT15M'
$t1 = $def.Triggers.Create(1)
$t1.StartBoundary = (Get-Date).AddMinutes(15).ToString('yyyy-MM-ddTHH:mm:ss')
$t1.Repetition.Interval = '{interval}'
$act = $def.Actions.Create(0)
$act.Path = '{executable}'
$act.Arguments = '{arguments}'
$registered = $root.RegisterTaskDefinition('{GUARD_TASK_NAME}', $def, 2, $null, $null, 3)
if (!$registered.Enabled -or $registered.Definition.Actions.Item(1).Arguments -ne '{arguments}') {{
  throw 'The registered task could not be verified.'
}}
Write-Output 'CleanDisk maintenance schedule installed'
"#
        ),
    )
}

fn task_ownership_script(cli: Option<&Path>) -> String {
    let executable = cli.map(path_for_powershell).unwrap_or_default();
    format!(
        r#"
$owned = $false
if ($null -ne $t -and $t.Definition.Actions.Count -eq 1 -and '{executable}' -ne '') {{
  $a = $t.Definition.Actions.Item(1)
  $knownMode = $a.Arguments -in '{READ_ONLY_ARGUMENTS}', '{LOW_SPACE_ARGUMENTS}', '{ETL_V1_ARGUMENTS}'
  $owned = $a.Type -eq 0 -and $a.Path -eq '{executable}' -and $knownMode -and
    $t.Definition.RegistrationInfo.Description -eq '{GUARD_TASK_MARKER}' -and
    $t.Definition.Principal.RunLevel -eq 0 -and $t.Definition.Principal.LogonType -eq 3
  if ($owned) {{
    $owned = (Get-PrincipalSid $t) -eq $sid
  }}
}}
"#
    )
}

pub fn export_and_pause_legacy_guard() -> Result<String, String> {
    let directory = default_db_path().with_file_name("maintenance");
    export_and_pause_legacy_at(&directory, "\\")
}

fn export_and_pause_legacy_at(directory: &Path, folder: &str) -> Result<String, String> {
    std::fs::create_dir_all(directory).map_err(|err| err.to_string())?;
    let document = directory.join(format!("CleanDisk-TempGuard-{}.xml", Uuid::new_v4()));
    let destination = path_for_powershell(&document);
    task_scheduler_script_at(
        folder,
        &format!(
            r#"
if ($null -ne $t -or !$knownLegacy -or !$legacy.Enabled) {{
  throw 'The selected task cannot be migrated from this installation.'
}}
if ($legacy.State -in 2, 4) {{ throw 'Wait for the legacy task to finish before pausing it.' }}
[IO.File]::WriteAllText('{destination}', $legacy.Xml, [Text.Encoding]::Unicode)
$legacy.Enabled = $false
$legacy = Find-CleanDiskTask '{LEGACY_TASK_NAME}'
if ($legacy.Enabled -or $legacy.State -in 2, 4) {{
  throw 'The legacy task could not be confirmed stopped. Its definition was exported.'
}}
Write-Output '{destination}'
"#
        ),
    )
}

pub fn uninstall_guard_task() -> Result<String, String> {
    let ownership = task_ownership_script(packaged_guard_cli().as_deref());
    task_scheduler_script(&format!(
        r#"
{ownership}
if ($null -eq $t) {{ Write-Output 'No CleanDisk schedule was found'; return }}
if (!$owned) {{ throw 'The existing task is external or belongs to another installation.' }}
$root.DeleteTask('{GUARD_TASK_NAME}', 0)
Write-Output 'CleanDisk maintenance schedule removed'
"#
    ))
}

pub fn get_guard_task_status() -> GuardTaskStatus {
    let ownership = task_ownership_script(packaged_guard_cli().as_deref());
    let status = task_scheduler_script(&format!(
        r#"
{ownership}
if ($null -eq $t) {{
  $legacyActive = $null -ne $legacy -and ($legacy.Enabled -or $legacy.State -in 2, 4)
  @{{
    state = $(if ($legacyActive) {{ 'ExternalTask' }} else {{ 'NotInstalled' }})
    enabled = $legacyActive
    legacy_can_pause = $legacyActive -and $knownLegacy -and $legacy.State -notin 2, 4
    legacy_paused = $null -ne $legacy -and !$legacyActive
    legacy_active = $legacyActive
  }} | ConvertTo-Json -Compress
  return
}}
@{{
  state = $(if ($owned) {{ 'Managed' }} else {{ 'ExternalTask' }})
  enabled = $t.Enabled
  last_run = $(if ($t.LastRunTime.Year -gt 2000) {{ $t.LastRunTime.ToString('o') }})
  next_run = $(if ($t.NextRunTime.Year -gt 2000) {{ $t.NextRunTime.ToString('o') }})
  last_result = $t.LastTaskResult
  low_space_only = $owned -and $a.Arguments -eq '{LOW_SPACE_ARGUMENTS}'
  automatic_isolation = $owned -and $a.Arguments -eq '{ETL_V1_ARGUMENTS}'
  legacy_active = $null -ne $legacy -and ($legacy.Enabled -or $legacy.State -in 2, 4)
}} | ConvertTo-Json -Compress
"#
    ))
    .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).map_err(|err| err.to_string()));
    let parsed = status.as_ref().ok();
    let state = parsed
        .and_then(|value| value["state"].as_str())
        .unwrap_or("Unavailable")
        .to_owned();
    let timestamp = |key: &str| {
        parsed
            .and_then(|value| value[key].as_str())
            .map(str::to_owned)
    };
    GuardTaskStatus {
        task_name: GUARD_TASK_NAME.to_owned(),
        installed: matches!(state.as_str(), "Managed" | "ExternalTask"),
        enabled: parsed.and_then(|value| value["enabled"].as_bool()),
        last_result: parsed.and_then(|value| value["last_result"].as_i64()),
        state,
        last_run: timestamp("last_run"),
        next_run: timestamp("next_run"),
        error: status.as_ref().err().cloned(),
        paused_until: maintenance_pause(&default_db_path()).ok().flatten(),
        low_space_only: parsed
            .and_then(|value| value["low_space_only"].as_bool())
            .unwrap_or(false),
        automatic_isolation: parsed
            .and_then(|value| value["automatic_isolation"].as_bool())
            .unwrap_or(false),
        legacy_can_pause: parsed
            .and_then(|value| value["legacy_can_pause"].as_bool())
            .unwrap_or(false),
        legacy_paused: parsed
            .and_then(|value| value["legacy_paused"].as_bool())
            .unwrap_or(false),
        legacy_active: parsed
            .and_then(|value| value["legacy_active"].as_bool())
            .unwrap_or(false),
        recent_runs: load_recent_guard_logs(&default_db_path(), 10).unwrap_or_default(),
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
    let conn = Connection::open_with_flags(db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let log_exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = 'guard_logs')",
        [],
        |row| row.get(0),
    )?;
    if !log_exists {
        return Ok(Vec::new());
    }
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

#[cfg(windows)]
#[test]
#[ignore = "Creates and removes dummy tasks in a uniquely named Task Scheduler folder"]
fn scheduler_migrates_and_installs_readonly_in_an_isolated_folder() {
    let id = format!("CleanDisk-Test-{}", Uuid::new_v4());
    let folder = format!("\\{id}");
    let backup = std::env::temp_dir().join(&id);
    let connection = r#"
$ErrorActionPreference = 'Stop'
$svc = New-Object -ComObject Schedule.Service
$svc.Connect()
$parent = $svc.GetFolder('\')
"#;
    run_task_scheduler_script(&format!(
        "{connection}\n$null = $parent.CreateFolder('{id}', $null)",
    ))
    .expect("create an isolated task folder");
    let run = std::panic::catch_unwind(|| {
        task_scheduler_script_at(
            &folder,
            &format!(
                r#"
$def = $svc.NewTask(0)
$def.Principal.UserId = $sid
$def.Principal.LogonType = 3
$def.Principal.RunLevel = 0
$t1 = $def.Triggers.Create(1)
$t1.StartBoundary = (Get-Date).AddDays(1).ToString('yyyy-MM-ddTHH:mm:ss')
$action = $def.Actions.Create(0)
$action.Path = "$env:WINDIR\System32\WindowsPowerShell\v1.0\powershell.exe"
$action.Arguments = '-NoProfile -File "C:\CleanDisk-Test-Missing\Guard-TempCleanup.ps1"'
$null = $root.RegisterTaskDefinition('{LEGACY_TASK_NAME}', $def, 2, $null, $null, 3)
"#
            ),
        )
        .unwrap();
        let cli = std::env::current_exe().unwrap();
        let conflict = install_guard_task_at(&cli, 24, true, false, &folder).unwrap_err();
        assert!(conflict.contains("Pause the legacy task"), "{conflict}");
        let exported = export_and_pause_legacy_at(&backup, &folder).unwrap();
        assert!(Path::new(&exported).is_file());
        install_guard_task_at(&cli, 24, true, false, &folder).unwrap();
        let observed = task_scheduler_script_at(
            &folder,
            &format!(
                r#"
if ($legacy.Enabled -or $t.Definition.Actions.Item(1).Arguments -ne '{LOW_SPACE_ARGUMENTS}' -or
    $t.Definition.Principal.RunLevel -ne 0 -or !$t.Definition.Settings.RunOnlyIfIdle) {{
  throw 'Unexpected scheduled task settings'
}}
Write-Output 'verified'
"#
            ),
        )
        .unwrap();
        assert_eq!(observed, "verified");
        std::fs::remove_file(exported).unwrap();
        std::fs::remove_dir(&backup).unwrap();
    });
    let clean = run_task_scheduler_script(&format!(
        r#"
{connection}
$fixtures = $svc.GetFolder('{folder}')
foreach ($name in '{GUARD_TASK_NAME}', '{LEGACY_TASK_NAME}') {{
  try {{ $fixtures.DeleteTask($name, 0) }} catch {{
    $reason = $_.Exception
    while ($reason.InnerException) {{ $reason = $reason.InnerException }}
    if ($reason.HResult -ne -2147024894) {{ throw }}
  }}
}}
$parent.DeleteFolder('{id}', 0)
"#
    ));
    clean.expect("remove the two test definitions and their test folder");
    if let Err(panic) = run {
        std::panic::resume_unwind(panic);
    }
}
