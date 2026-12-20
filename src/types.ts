export type RiskTier = "L0" | "L1" | "L2" | "L3" | "L4" | "L5";
export type VaultMode = "same_volume" | "cross_volume" | "recycle_bin" | "permanent_delete";
export type ThemeMode = "system" | "light" | "dark";
export type ResolvedTheme = "light" | "dark";
export type ScanSpeed = "balanced" | "fast";
export type DuplicateFileCategory =
  | "all"
  | "video"
  | "image"
  | "archive"
  | "installer"
  | "document"
  | "audio";

export type RuleCategory =
  | "system_core"
  | "windows_update"
  | "system_temp"
  | "ms365_accounts"
  | "cloud_sync"
  | "ai_agent"
  | "dev_toolchain"
  | "browser_cache"
  | "desktop_app"
  | "unknown_large";

export interface VolumeInfo {
  root: string;
  label: string;
  filesystem: string;
  drive_type: string;
  total_bytes: number;
  free_bytes: number;
  used_bytes: number;
  free_percent: number;
  is_system_drive: boolean;
}

export interface VolumeAccounting {
  volume_used_bytes: number;
  measured_ondisk_bytes: number;
  measured_apparent_bytes: number;
  cloud_only_apparent_bytes: number;
  ntfs_gap_bytes: number;
  inaccessible_dirs: number;
  elevatable_denied_dirs?: number;
  is_elevated: boolean;
}

export interface DirNode {
  path: string;
  name: string;
  parent_path: string | null;
  depth: number;
  apparent_bytes: number;
  ondisk_bytes: number;
  file_count: number;
  dir_count: number;
  cloud_only_files: number;
  cloud_only_apparent_bytes: number;
  is_reparse_point: boolean;
  reparse_target: string | null;
  risk_hint: RiskTier;
  category_hint: RuleCategory;
  access_denied: boolean;
  can_elevate?: boolean;
}

export interface CloudRootSummary {
  path: string;
  apparent_bytes: number;
  ondisk_bytes: number;
  cloud_only_files: number;
  local_hydrated_files: number;
}

export interface ReparseEdge {
  source_path: string;
  target_path: string;
  kind: "junction" | "symlink" | "cloud" | "other";
  target_exists: boolean;
  cross_volume: boolean;
}

export interface LargeFileEntry {
  path: string;
  name: string;
  apparent_bytes: number;
  ondisk_bytes: number;
  modified_at: string | null;
  is_cloud_only: boolean;
}

export interface CategoryBreakdown {
  category: RuleCategory;
  ondisk_bytes: number;
  apparent_bytes: number;
  file_count: number;
}

export interface ScanProgress {
  root_path?: string;
  scanned_files: number;
  scanned_dirs: number;
  ondisk_bytes: number;
  apparent_bytes: number;
  current_path: string;
  elapsed_ms: number;
  preview?: { folders: ScanPreviewEntry[]; files: ScanPreviewEntry[] };
}

export interface ScanPreviewEntry { path: string; bytes: number }

export interface ScanSnapshot {
  id: string;
  root_path: string;
  scanned_at: string;
  duration_ms: number;
  scan_mode: string;
  volume: VolumeInfo | null;
  accounting: VolumeAccounting;
  total_files: number;
  total_dirs: number;
  dirs: DirNode[];
  cloud_roots: CloudRootSummary[];
  reparse_edges: ReparseEdge[];
  top_large_files: LargeFileEntry[];
  categories: CategoryBreakdown[];
}

export interface SystemOverview {
  is_elevated: boolean;
  volumes: VolumeInfo[];
  db_path: string;
  latest_snapshot: ScanSnapshot | null;
}

export interface DirGrowthItem {
  path: string;
  previous_bytes: number;
  current_bytes: number;
  delta_bytes: number;
  category_hint: RuleCategory;
  risk_hint: RiskTier;
}

export interface SnapshotDiff {
  inaccessible_dirs?: number;
  unattributed_bytes?: number;
  base_snapshot_id: string;
  current_snapshot_id: string;
  base_scanned_at: string;
  current_scanned_at: string;
  free_space_delta_bytes: number;
  measured_ondisk_delta_bytes: number;
  top_growers: DirGrowthItem[];
  top_shrinkers: DirGrowthItem[];
}

export interface CandidateMatch {
  rule_id: string;
  exclude_patterns: string[];
  pack_id: string;
  name_en: string;
  name_zh: string;
  tier: RiskTier;
  category: RuleCategory;
  action: string;
  rebuild_cost: string;
  matched_paths: string[];
  matched_path_sizes?: number[];
  eligible_bytes: number;
  eligible_files: number;
  min_age_minutes: number | null;
  min_age_days: number | null;
  need_admin: boolean;
  guard_eligible: boolean;
  recommended?: boolean;
  opt_in_only: boolean;
  required_closed_processes: string[];
  description_en: string;
  description_zh: string;
}

export interface CleanActionItem {
  rule_id: string;
  path: string;
  tier: RiskTier;
  action: string;
  estimated_bytes: number;
  estimated_files: number;
  need_admin: boolean;
  min_age_minutes: number | null;
  min_age_days: number | null;
  exclude_patterns: string[];
  required_closed_processes: string[];
}

export interface CleanPlan {
  generated_at: string;
  scan_stamp: string;
  approval_hash: string;
  plan_canonical: string;
  total_bytes: number;
  actions_preview: CleanActionItem[];
}

export interface PlanEvaluationResponse {
  history_notes?: Record<string, "restored" | "recurring">;
  summary: {
    total_reclaimable_l4_bytes: number;
    total_reclaimable_l3_bytes: number;
    total_special_l2_bytes: number;
    total_os_api_l1_bytes: number;
    candidates: CandidateMatch[];
  };
  plan: CleanPlan;
  protected_installed_app_count: number;
}

export interface LockingProcess {
  pid: number;
  app_name: string;
  service_short_name: string;
}

export interface ActionExecutionDetail {
  rule_id: string;
  path: string;
  status: string;
  moved_items: number;
  skipped_items: number;
  bytes_processed: number;
  planned_bytes?: number;
  locking_processes: LockingProcess[];
  detail: string;
}

export interface AsarAppReport {
  app_root: string;
  asar_path: string;
  expected_unpacked: number;
  present_unpacked: number;
  missing_total: number;
  real_missing: number;
  missing_bytes: number;
  status: "ok" | "warn_upstream_unpacked" | "broken" | "no_unpacked_files" | "read_error";
  sample_real_missing: string[];
  error: string | null;
}

export interface PlanExecutionResult {
  session_id: string;
  approval_hash: string;
  preflight_token?: string | null;
  track_mode: VaultMode;
  dry_run: boolean;
  cancelled?: boolean;
  vault_root: string | null;
  total_moved_items: number;
  total_skipped_items: number;
  total_failed_items?: number;
  total_changed_items?: number;
  total_unverified_items?: number;
  total_bytes_processed: number;
  free_bytes_before: number;
  free_bytes_after: number;
  actual_freed_bytes?: number | null;
  volume_space?: { root: string; before: number | null; after: number | null }[];
  space_estimate?: { root: string; immediate_bytes: number; shared_bytes: number; unknown_files: number }[];
  details: ActionExecutionDetail[];
  skipped_reasons?: string[];
  health_check_ran: boolean;
  broken_electron_apps: number;
  health_reports: AsarAppReport[];
  rollback_recommended: boolean;
}

export interface AccountsAuditReport {
  outlook_profiles: string[];
  outlook_stores: Array<{
    path: string;
    file_name: string;
    kind: string;
    size_bytes: number;
    modified_at: string | null;
    is_protected_pst: boolean;
    likely_orphan: boolean;
    recommendation_en: string;
    recommendation_zh: string;
  }>;
  onedrive_folders: Array<{
    path: string;
    account_email: string | null;
    is_registered_active: boolean;
    has_cloud_reparse_tag: boolean;
    apparent_bytes: number;
    ondisk_bytes: number;
    cloud_only_files: number;
    local_hydrated_files: number;
    recommendation_en: string;
    recommendation_zh: string;
  }>;
  user_profiles: Array<{
    sid: string;
    profile_path: string;
    username: string;
    exists_on_disk: boolean;
    is_current_user: boolean;
    is_special_system: boolean;
    is_loaded: boolean;
  }>;
  wam_cache_bytes: number;
}

export interface DehydrationReport {
  root_path: string;
  dry_run: boolean;
  eligible_files: number;
  dehydrated_files: number;
  skipped_pinned_files: number;
  skipped_already_cloud: number;
  failed_files: number;
  reclaimable_bytes: number;
  sample_paths: string[];
  errors: string[];
}

export interface WindowsUpgradeState {
  windows_old_exists: boolean;
  windows_old_bytes: number;
  windows_old_age_days: number | null;
  within_10_day_rollback_window: boolean;
  upgrade_staging_bytes: number;
  update_download_bytes: number;
  is_elevated: boolean;
}

export interface DismCleanupResult {
  dry_run: boolean;
  reset_base: boolean;
  exit_code: number;
  command_line: string;
  stdout_tail: string;
  stderr_tail: string;
  succeeded: boolean;
}

export interface MsiAuditReport {
  installer_dir: string;
  total_msi_msp_files: number;
  total_bytes: number;
  referenced_files: number;
  referenced_bytes: number;
  orphan_files: number;
  orphan_bytes: number;
  top_products: Array<{
    display_name: string;
    package_path: string;
    bytes: number;
  }>;
  sample_orphans: string[];
  note: string;
}

export interface ProfileDeleteResult {
  sid: string;
  profile_path: string;
  dry_run: boolean;
  succeeded: boolean;
  message: string;
}

export interface RelocationValidation {
  allowed: boolean;
  warnings: string[];
  blockers: string[];
}

export interface RelocationJob {
  job_id: string;
  src_path: string;
  dst_path: string;
  bak_path: string;
  stage: "init" | "copied" | "checked" | "synced" | "linked" | "cleaning" | "rolled_back" | "cleaned";
  file_count: number;
  total_bytes: number;
  manifest_hash: string;
  last_message: string;
  created_at: string;
  updated_at: string;
}

export interface RelocationStepReport {
  job: RelocationJob;
  blocked: boolean;
  locking_processes: LockingProcess[];
  recent_writes: string[];
  unexpected_dst_files: string[];
  message: string;
}

export interface VaultSession {
  session_id: string;
  created_at: string;
  plan_hash: string;
  mode: string;
  vault_root: string;
  cooling_until: string;
  total_bytes: number;
  item_count: number;
  status: string;
}

export interface VaultItem {
  id: number;
  session_id: string;
  rule_id: string;
  orig_path: string;
  vault_path: string;
  is_dir: boolean;
  size_bytes: number;
  moved_at: string;
  item_status: string;
}

export interface RecycleBinQuotaInfo {
  drive_root: string;
  max_capacity_bytes: number;
  current_used_bytes: number;
  current_item_count: number;
  remaining_bytes: number;
  nuke_on_delete_enabled: boolean;
}

export interface RecycleBinEntry {
  index_path: string;
  content_path: string;
  original_path: string;
  original_size_bytes: number;
  deleted_at: string;
  format_version: number;
}

export interface GuardRunReport {
  ran_at: string;
  dry_run: boolean;
  total_deleted_files: number;
  total_skipped_files: number;
  total_freed_bytes: number;
  total_quarantined_files?: number;
  total_quarantined_bytes?: number;
  items: Array<{
    rule_id: string;
    path: string;
    deleted_files: number;
    skipped_files: number;
    freed_bytes: number;
    quarantined_files?: number;
    quarantined_bytes?: number;
  }>;
}

export interface GuardTaskStatus {
  task_name: string;
  installed: boolean;
  state: string;
  last_run: string | null;
  next_run: string | null;
  recent_runs: GuardRunReport[];
}

export interface RulePack {
  pack_id: string;
  version: string;
  name_en: string;
  name_zh: string;
  rules: Array<{
    id: string;
    name_en: string;
    name_zh: string;
    tier: RiskTier;
    category: RuleCategory;
    action: string;
    rebuild_cost: string;
    description_en: string;
    description_zh: string;
  }>;
}

export interface QuickFolderItem {
  id: string;
  label_zh: string;
  label_en: string;
  path: string;
}

export interface DuplicateScanProgress {
  stage: "enumerate" | "prehash" | "fullhash" | "done" | string;
  scanned_files: number;
  candidate_files: number;
  hashed_files: number;
  elapsed_ms: number;
}

export interface DuplicateFileItem {
  path: string;
  name: string;
  dir_path: string;
  size_bytes: number;
  modified_at: string | null;
  keep_recommended: boolean;
}

export interface DuplicateGroup {
  hash: string;
  size_bytes: number;
  wasted_bytes: number;
  extension: string;
  same_volume: boolean;
  files: DuplicateFileItem[];
}

export interface DuplicateScanReport {
  scanned_roots: string[];
  duration_ms: number;
  total_files_seen: number;
  skipped_protected_or_cloud: number;
  hardlink_collapsed: number;
  group_count: number;
  duplicate_file_count: number;
  total_wasted_bytes: number;
  groups: DuplicateGroup[];
}

export interface HardlinkBatchReport {
  linked_count: number;
  failed_count: number;
  freed_bytes: number;
  errors: string[];
}

export interface CpuInfo {
  brand: string;
  vendor: string;
  identifier: string;
  architecture: string;
  socket: string;
  physical_cores: number;
  logical_threads: number;
  performance_cores: number | null;
  efficiency_cores: number | null;
  base_mhz: number;
  max_mhz: number;
  l1_cache_kb: number;
  l2_cache_kb: number;
  l3_cache_kb: number;
  virtualization_enabled: boolean | null;
}

export interface MemoryModuleInfo {
  locator: string;
  bank_locator: string;
  manufacturer: string;
  part_number: string;
  serial_number: string;
  form_factor: string;
  memory_type: string;
  size_mb: number;
  speed_mhz: number;
  data_width_bits: number;
  configured_voltage_mv: number;
}

export interface MemoryInfo {
  total_bytes: number;
  available_bytes: number;
  used_bytes: number;
  load_percent: number;
  total_commit_bytes: number;
  available_commit_bytes: number;
  used_slots: number;
  total_slots: number;
  modules: MemoryModuleInfo[];
}

export interface GpuInfo {
  name: string;
  vendor: string;
  vendor_id: number;
  device_id: number;
  dedicated_vram_bytes: number;
  dedicated_system_bytes: number;
  shared_memory_bytes: number;
  driver_version: string;
  driver_date: string;
}

export interface DisplayInfo {
  name: string;
  width: number;
  height: number;
  refresh_hz: number;
  bits_per_pel: number;
  scale_percent: number;
  is_primary: boolean;
}

export interface PhysicalDiskInfo {
  index: number;
  model: string;
  firmware: string;
  serial_number: string;
  bus_type: string;
  media_type: string;
  size_bytes: number;
  logical_sector_bytes: number;
  physical_sector_bytes: number;
  trim_enabled: boolean | null;
  temperature_c: number | null;
  warning_temp_c: number | null;
  critical_temp_c: number | null;
  removable: boolean;
}

export interface BoardBiosInfo {
  system_manufacturer: string;
  system_product: string;
  system_serial: string;
  system_sku: string;
  system_family: string;
  chassis_type: string;
  board_manufacturer: string;
  board_product: string;
  board_version: string;
  board_serial: string;
  bios_vendor: string;
  bios_version: string;
  bios_date: string;
  bios_rom_size_mb: number;
  firmware_type: string;
  secure_boot: boolean | null;
  tpm_present: boolean | null;
}

export interface OsInfo {
  product_name: string;
  edition_id: string;
  display_version: string;
  build_number: string;
  architecture: string;
  computer_name: string;
  username: string;
  domain: string;
  locale: string;
  install_date_unix: number | null;
  boot_time_unix: number;
  uptime_seconds: number;
  is_elevated: boolean;
  power_plan: string;
}

export interface BatteryInfo {
  present: boolean;
  ac_connected: boolean;
  charging: boolean;
  percent: number | null;
  life_remaining_seconds: number | null;
  battery_saver: boolean;
  device_name: string;
  manufacturer: string;
  chemistry: string;
  design_capacity_mwh: number | null;
  design_voltage_mv: number | null;
}

export interface NetworkAdapterInfo {
  name: string;
  description: string;
  kind: string;
  mac_address: string;
  ipv4: string;
  speed_mbps: number | null;
  connected: boolean;
}

export interface HardwareReport {
  cpu: CpuInfo;
  memory: MemoryInfo;
  gpus: GpuInfo[];
  display: DisplayInfo | null;
  displays: DisplayInfo[];
  disks: PhysicalDiskInfo[];
  network: NetworkAdapterInfo[];
  board: BoardBiosInfo;
  os: OsInfo;
  battery: BatteryInfo;
}

export interface HardwareLiveMetrics {
  cpu_usage_percent: number;
  memory_used_bytes: number;
  memory_total_bytes: number;
  memory_load_percent: number;
  memory_used_commit_bytes: number;
  memory_total_commit_bytes: number;
  uptime_seconds: number;
  battery: BatteryInfo;
}

export interface CleanupEvalProgress {
  request_id?: number | null;
  volume?: string | null;
  checked_rules: number;
  total_rules: number;
  matched_rules: number;
  found_bytes: number;
  current_rule_zh: string;
  current_rule_en: string;
}

export interface CleanupExecProgress {
  phase: "verify" | "lock_check" | "moving" | "health_check" | "done" | string;
  completed_actions: number;
  total_actions: number;
  completed_targets?: number;
  total_targets?: number;
  moved_items: number;
  bytes_processed: number;
  current_path: string;
  dry_run: boolean;
}

export interface ObservedFolderStat {
  path: string;
  exists: boolean;
  ondisk_bytes: number;
  file_count: number;
}

export type ThinkingParamStyle =
  | "reasoning_effort"
  | "thinking_toggle"
  | "enable_thinking_bool"
  | "none";

export type ThinkingSupportSource =
  | "api_metadata"
  | "official_spec"
  | "live_probe"
  | "unknown";

export interface ModelThinkingCapability {
  configurable: boolean;
  param_style: ThinkingParamStyle;
  levels: string[];
  source: ThinkingSupportSource;
  note_zh?: string | null;
  note_en?: string | null;
}

export interface AiModelInfo {
  id: string;
  label: string;
  owned_by: string | null;
  release_date: string | null;
  created: number | null;
  thinking?: ModelThinkingCapability | null;
}

export interface FetchModelsResponse {
  api_version: string;
  resolved_base_url: string;
  checked_url: string;
  total_fetched: number;
  filtered_out: number;
  models: AiModelInfo[];
}

export interface ImAppSummary {
  app_id: string;
  app_name_zh: string;
  app_name_en: string;
  root_path: string;
  chat_db_protected_bytes: number;
  attachment_dirs: string[];
  attachment_bytes: number;
  pure_cache_dirs: string[];
  pure_cache_bytes: number;
  is_on_system_drive: boolean;
}

export interface ImStorageAudit {
  apps: ImAppSummary[];
  total_protected_db_bytes: number;
  total_attachment_bytes: number;
  total_pure_cache_bytes: number;
  all_attachment_dirs: string[];
}

export interface VhdxDiskInfo {
  id: string;
  label: string;
  kind: "wsl2" | "docker" | string;
  vhdx_path: string;
  apparent_bytes: number;
  ondisk_bytes: number;
  is_sparse: boolean;
  is_running: boolean;
  state_code: number | null;
}

export interface VhdxInternalDir {
  path: string;
  bytes: number;
  clean_kind?: "cache" | "container" | "user_dir" | "readonly" | string;
}

export interface WslCleanupReport {
  distro: string;
  action_kind: string;
  target_path: string;
  before_used_bytes: number | null;
  after_used_bytes: number | null;
  freed_internal_bytes: number;
  fstrim_ran: boolean;
  detail: string;
}

export interface VhdxCompactReport {
  vhdx_path: string;
  dry_run: boolean;
  method: "optimize_vhd" | "diskpart_readonly" | "dry_run" | string;
  wsl_was_shutdown: boolean;
  before_bytes: number;
  after_bytes: number;
  before_ondisk_bytes: number;
  after_ondisk_bytes: number;
  freed_bytes: number;
  host_free_before?: number | null;
  host_free_after?: number | null;
  internal_used_bytes?: number | null;
  estimated_reclaimable_bytes?: number | null;
  fstrim_ran?: boolean;
  top_internal_dirs?: VhdxInternalDir[];
  elapsed_ms: number;
  detail: string;
}

export type OrphanConfidence = "high" | "review";

export interface OrphanCandidate {
  id: string;
  kind: "ide_workspace" | "jetbrains_old_version" | "orphaned_updater" | "appdata_leftover" | string;
  confidence: OrphanConfidence;
  path: string;
  app_or_project_name: string;
  missing_target: string | null;
  size_bytes: number;
  file_count: number;
  inactive_days: number;
  reason_zh: string;
  reason_en: string;
}

export interface OrphanScanReport {
  duration_ms: number;
  high_confidence_bytes: number;
  review_bytes: number;
  candidates: OrphanCandidate[];
}

export interface QuarantineReport {
  session_id: string;
  mode: VaultMode;
  moved_items: number;
  skipped_items: number;
  moved_bytes: number;
  vault_root: string;
  skipped_reasons: string[];
}

export interface AppMetadata {
  name: string;
  version: string;
  developer: string;
  contributors: string;
  license: string;
  repository_url: string;
  releases_url: string;
  issues_url: string;
  tech_stack: string;
}

export interface UpdateCheckResult {
  status: "up_to_date" | "update_available" | "no_releases";
  current_version: string;
  latest_version: string | null;
  release_name: string | null;
  release_notes: string | null;
  published_at: string | null;
  release_url: string;
  download_url: string | null;
  download_name: string | null;
  download_size: number | null;
  checksum_url?: string | null;
  checked_at: string;
}

export interface UpdateDownloadProgress {
  downloaded_bytes: number;
  total_bytes: number;
  percent: number | null;
}

export interface DownloadedUpdate {
  file_path: string;
  file_name: string;
  total_bytes: number;
  sha256_verified: boolean;
}

export interface InstalledAppEntry {
  id: string;
  name: string;
  publisher: string | null;
  version: string | null;
  install_date: string | null;
  install_path: string | null;
  reported_bytes: number | null;
  registry_hive: string;
  registry_key: string;
  is_windows_installer: boolean;
  can_uninstall: boolean;
  is_stale_entry: boolean;
  is_browser_app?: boolean;
}

export interface LeftoverFileItem {
  path: string;
  kind: "install_dir" | "appdata" | "programdata" | "shortcut" | string;
  size_bytes: number;
  file_count: number;
  confidence: "high" | "review" | string;
  reason: string;
}

export interface LeftoverRegistryItem {
  hive: string;
  key_path: string;
  value_name: string | null;
  kind: "uninstall_key" | "software_key" | "startup_value" | "app_path" | string;
  confidence: "high" | "review" | string;
  reason: string;
}

export interface AppLeftoverReport {
  app_id: string;
  app_name: string;
  still_registered: boolean;
  files: LeftoverFileItem[];
  registry_items: LeftoverRegistryItem[];
  total_file_bytes: number;
}

export interface UninstallLaunchResult {
  app_id: string;
  app_name: string;
  launched: boolean;
  exit_code: number | null;
  still_registered: boolean;
  leftovers: AppLeftoverReport;
}

export interface AppLeftoverCleanResult {
  preflight_token?: string | null;
  eligible_files: number;
  files_cleaned: number;
  files_skipped: number;
  bytes_freed: number;
  actual_freed_bytes?: number | null;
  track_mode?: VaultMode | null;
  vault_session_id: string | null;
  registry_cleaned: number;
  registry_failed: number;
  registry_backup_path: string | null;
  needs_admin_count: number;
  errors: string[];
}
