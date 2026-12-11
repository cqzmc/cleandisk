<script setup lang="ts">
import { computed, nextTick, onMounted, onUnmounted, ref, watch } from "vue";
import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import Icon, { type IconName } from "./components/Icon.vue";
import DiskAnalysis from "./components/DiskAnalysis.vue";
import ApprovalDrawer from "./components/ApprovalDrawer.vue";
import DuplicatesPanel from "./components/DuplicatesPanel.vue";
import SystemPanel from "./components/SystemPanel.vue";
import RelocatePanel from "./components/RelocatePanel.vue";
import VaultRecyclePanel from "./components/VaultRecyclePanel.vue";
import OrphansImPanel from "./components/OrphansImPanel.vue";
import VhdxCompactPanel, { vhdxBusy } from "./components/VhdxCompactPanel.vue";
import AiCleanupReview from "./components/AiCleanupReview.vue";
import AiAnalysisDrawer from "./components/AiAnalysisDrawer.vue";
import SpecialCleanupDialog, { type AuditKind } from "./components/SpecialCleanupDialog.vue";
import SpecialCleanupPanel, { type SpecialToolKind } from "./components/SpecialCleanupPanel.vue";
import AppSelect, { type AppSelectGroup } from "./components/AppSelect.vue";
import RightDrawer from "./components/RightDrawer.vue";
import WindowControls from "./components/WindowControls.vue";
import PathContextMenu from "./components/PathContextMenu.vue";
import ToastHost from "./components/ToastHost.vue";
import ConfirmDialogHost from "./components/ConfirmDialogHost.vue";
import { confirmState, openPathMenu, pushToast, revealInExplorer } from "./uiFeedback";
import {
  aiDeviceState,
  aiDuplicatesByDrive,
  aiMigrationState,
  aiProcessesState,
  aiResultCache,
  aiSpecialistsState,
  aiStartupState,
  aiSystemSubTab,
  fileExtensionLabel,
  toMiB,
  toSignedMiB,
  type AiContextItem,
  type AiContextMetric,
  type AiLocalItemMeta,
  type AiPageContext,
} from "./aiContext";
import { containsPath, observedCleanupFolders, normalizePath, summarizeStorageCategories } from "./scanInsights";
import { cleanupPathBytes, cleanupPathKey, isCleanupAction, overlapsCleanupPath, selectCleanupPaths } from "./cleanupSelection";
import SettingsWorkspace, { type SettingsTab } from "./components/SettingsWorkspace.vue";
import { CATEGORY_LABELS, formatBytes, formatSignedBytes, TIER_META } from "./format";
import type {
  AppMetadata,
  CandidateMatch,
  CleanPlan,
  CleanupEvalProgress,
  DirNode,
  DownloadedUpdate,
  PlanEvaluationResponse,
  PlanExecutionResult,
  ResolvedTheme,
  RiskTier,
  RuleCategory,
  ScanProgress,
  ScanSnapshot,
  ScanSpeed,
  SnapshotDiff,
  SystemOverview,
  ThemeMode,
  UpdateCheckResult,
  UpdateDownloadProgress,
  VaultMode,
} from "./types";

type Workspace = "analysis" | "cleanup" | "recovery" | "system";
type CleanupView = "cleaner" | "specialists" | "duplicates" | "relocate";
type CleanerPreset = "all" | "special" | `tier:${RiskTier}` | `cat:${RuleCategory}`;

function readPref<T extends string>(key: string, fallback: T): T {
  try {
    return (localStorage.getItem(key) as T) || fallback;
  } catch {
    return fallback;
  }
}

function readThemePref(): ThemeMode {
  const saved = readPref<string>("cleandisk.theme", "system");
  return saved === "light" || saved === "dark" || saved === "system" ? saved : "system";
}

function readRetainedPaths(): string[] {
  try {
    const paths: unknown = JSON.parse(localStorage.getItem("cleandisk.cleanup.retainedPaths") ?? "[]");
    return Array.isArray(paths) ? paths.filter((path): path is string => typeof path === "string" && !!path.trim()) : [];
  } catch {
    return [];
  }
}

const locale = ref<"zh" | "en">(readPref("cleandisk.locale", "zh"));
const themeMode = ref<ThemeMode>(readThemePref());
const systemPrefersDark = ref(
  typeof window !== "undefined" &&
    window.matchMedia?.("(prefers-color-scheme: dark)").matches
);
const resolvedTheme = computed<ResolvedTheme>(() =>
  themeMode.value === "system"
    ? systemPrefersDark.value
      ? "dark"
      : "light"
    : themeMode.value
);

const scanSpeed = ref<ScanSpeed>(readPref("cleandisk.speed", "balanced"));
const defaultTrack = ref<VaultMode>(readPref("cleandisk.track", "recycle_bin"));
const defaultCoolingHours = ref<number>(Number(readPref("cleandisk.cooling", "72")) || 72);
const autoCheckUpdates = ref<boolean>(readPref<string>("cleandisk.update.autoCheck", "true") !== "false");
const minimizeToTray = ref<boolean>(
  readPref<string>("cleandisk.window.minimizeToTray", "true") !== "false"
);

const appMeta = ref<AppMetadata>({
  name: "CleanDisk",
  version: "0.1.1",
  developer: "cqzmc",
  contributors: "CleanDisk Contributors",
  license: "MIT",
  repository_url: "https://github.com/cqzmc/cleandisk",
  releases_url: "https://github.com/cqzmc/cleandisk/releases",
  issues_url: "https://github.com/cqzmc/cleandisk/issues",
  tech_stack: "Rust · Tauri 2 · Vue 3",
});
function readCachedUpdateInfo(): UpdateCheckResult | null {
  try {
    const raw = localStorage.getItem("cleandisk.update.cachedResult");
    if (!raw) return null;
    const parsed = JSON.parse(raw) as UpdateCheckResult;
    if (parsed && typeof parsed.status === "string" && typeof parsed.current_version === "string") {
      return parsed;
    }
  } catch {}
  return null;
}

const updateInfo = ref<UpdateCheckResult | null>(readCachedUpdateInfo());
const checkingUpdate = ref(false);
const updateError = ref("");
const downloadingUpdate = ref(false);
const updateDownloadPercent = ref<number | null>(null);
const downloadedUpdate = ref<DownloadedUpdate | null>(null);
let updateIdleTimer: number | null = null;
const UPDATE_CHECK_INTERVAL_MS = 12 * 60 * 60 * 1000;

const sidebarCollapsed = ref(false);
const settingsOpen = ref(false);
const aiDrawerOpen = ref(false);
const settingsTab = ref<SettingsTab>("general");
const workspace = ref<Workspace>("analysis");
const recoverySection = ref<"vault" | "recycle">("vault");
const recoverySession = ref("");
const cleanupView = ref<CleanupView>("cleaner");
const cleanupQuery = ref("");
const settingsTrigger = ref<HTMLButtonElement | null>(null);
const workspaceScroll = ref<HTMLElement | null>(null);

const overview = ref<SystemOverview | null>(null);
const loadingOverview = ref(true);
interface DriveSnapshotCache {
  snapshot: ScanSnapshot | null;
  diff: SnapshotDiff | null;
  loaded: boolean;
}
interface DrivePlanCache {
  planResp: PlanEvaluationResponse;
  selectedPathKeys: Set<string>;
  skippedPaths: string[];
  expandedRuleIds: Set<string>;
  preset: CleanerPreset;
  evaluatedAt: number;
  snapshotId: string | null;
}

function driveKey(root: string): string {
  const norm = normalizePath(root);
  return norm.length >= 2 && norm[1] === ":" ? norm.slice(0, 2) : norm;
}

function formatCacheTime(ts: number): string {
  const date = new Date(ts);
  return `${String(date.getHours()).padStart(2, "0")}:${String(date.getMinutes()).padStart(2, "0")}`;
}

const EMPTY_RULE_SET = new Set<string>();
const snapshotCache = ref<Record<string, DriveSnapshotCache>>({});
const loadingSnapshots = ref<Record<string, boolean>>({});
const driveLoadSeq: Record<string, number> = {};
const folderSnapshot = ref<ScanSnapshot | null>(null);

const planCache = ref<Record<string, DrivePlanCache>>({});
const presetByDrive = ref<Record<string, CleanerPreset>>({});
const contextualCandidatesByDrive = ref<Record<string, CandidateMatch[]>>({});
const contextualRootByDrive = ref<Record<string, string>>({});
const evaluatingDrives = ref<Record<string, boolean>>({});
const contextualScanningDrives = ref<Record<string, boolean>>({});
const evalProgressByDrive = ref<Record<string, CleanupEvalProgress | null>>({});
const evalStartedAtByDrive = ref<Record<string, number>>({});
const contextualStartedAtByDrive = ref<Record<string, number>>({});
const dupScanningDrives = ref<Record<string, boolean>>({});
const dupScopeByDrive = ref<Record<string, string>>({});
const visitedDupDrives = ref<string[]>([]);
const buildingPlan = ref(false);
const approvalPlan = ref<CleanPlan | null>(null);
const approvalDrive = ref("");
const approvalSource = ref<"cleaner" | "im" | "large_files" | "observed">("cleaner");
const specialToolStatus = ref<Record<string, string>>({});
const imPresetSeq = ref(0);
const imRefreshSeq = ref(0);
const vhdxDialogOpen = ref(false);

function openVhdxDialog() {
  if (vhdxBusy.value) return;
  vhdxDialogOpen.value = true;
}

function closeVhdxDialog() {
  if (vhdxBusy.value) return;
  vhdxDialogOpen.value = false;
}

function openImDuplicatesPreset() {
  registerVisitedDupDrive(selectedDrive.value);
  switchCleanup("duplicates");
  void nextTick(() => {
    imPresetSeq.value += 1;
  });
}

const scanning = ref(false);
const elevatingScan = ref(false);
const elevatingTarget = ref("");
const cancellingScan = ref(false);
const scanningDrive = ref("");
const scanProgress = ref<ScanProgress | null>(null);
const scanStartedAt = ref(0);
const cancellingEvalByDrive = ref<Record<string, boolean>>({});
const showAllPathsRuleIds = ref<Set<string>>(new Set());
const showProjectScanBar = ref(false);
const nowTick = ref(performance.now());
let bgClockTimer: number | null = null;

const selectedDrive = ref("C:\\");
const explorerPath = ref("C:\\");
const currentDriveKey = computed(() => driveKey(selectedDrive.value));
const driveSnapshot = computed<ScanSnapshot | null>(
  () => snapshotCache.value[currentDriveKey.value]?.snapshot ?? null
);
const latestDiff = computed<SnapshotDiff | null>(
  () => snapshotCache.value[currentDriveKey.value]?.diff ?? null
);
const loadingSnapshot = computed(() => Boolean(loadingSnapshots.value[currentDriveKey.value]));
const snapshot = computed(() => folderSnapshot.value ?? driveSnapshot.value);

const currentPlanEntry = computed<DrivePlanCache | null>(
  () => planCache.value[currentDriveKey.value] ?? null
);
const planResp = computed<PlanEvaluationResponse | null>(
  () => currentPlanEntry.value?.planResp ?? null
);
const contextualCandidates = computed<CandidateMatch[]>(
  () => contextualCandidatesByDrive.value[currentDriveKey.value] ?? []
);
const selectedPathKeys = computed<Set<string>>(
  () => currentPlanEntry.value?.selectedPathKeys ?? EMPTY_RULE_SET
);
const retainedPaths = ref<string[]>(readRetainedPaths());
const retainedPathsOnDrive = computed(() => retainedPaths.value.filter(
  (path) => driveKey(path) === currentDriveKey.value
));
const expandedRuleIds = computed<Set<string>>(
  () => currentPlanEntry.value?.expandedRuleIds ?? EMPTY_RULE_SET
);
const cleanerPreset = computed<CleanerPreset>({
  get: () =>
    currentPlanEntry.value?.preset ?? presetByDrive.value[currentDriveKey.value] ?? "all",
  set: (val) => {
    const key = currentDriveKey.value;
    presetByDrive.value = { ...presetByDrive.value, [key]: val };
    const entry = planCache.value[key];
    if (entry) {
      planCache.value = { ...planCache.value, [key]: { ...entry, preset: val } };
    }
  },
});
const contextualRoot = computed<string>({
  get: () => contextualRootByDrive.value[currentDriveKey.value] ?? "",
  set: (val) => {
    contextualRootByDrive.value = { ...contextualRootByDrive.value, [currentDriveKey.value]: val };
  },
});

const isEvaluatingCurrent = computed(() => Boolean(evaluatingDrives.value[currentDriveKey.value]));
const isCancellingEvalCurrent = computed(() =>
  Boolean(cancellingEvalByDrive.value[currentDriveKey.value])
);
const isScanningViewedDrive = computed(
  () =>
    workspace.value === "analysis" &&
    (scanning.value || elevatingScan.value) &&
    driveKey(scanningDrive.value) === currentDriveKey.value
);
const isContextualCurrent = computed(() =>
  Boolean(contextualScanningDrives.value[currentDriveKey.value])
);
const evalProgress = computed<CleanupEvalProgress | null>(
  () => evalProgressByDrive.value[currentDriveKey.value] ?? null
);
const scanElapsedMs = computed(() =>
  scanStartedAt.value ? Math.max(0, nowTick.value - scanStartedAt.value) : 0
);
const cleanupElapsedMs = computed(() => {
  const key = currentDriveKey.value;
  const started = isEvaluatingCurrent.value
    ? evalStartedAtByDrive.value[key]
    : contextualStartedAtByDrive.value[key];
  return started ? Math.max(0, nowTick.value - started) : 0;
});
const activeEvalDriveKeys = computed(() =>
  Object.keys(evaluatingDrives.value).filter((k) => evaluatingDrives.value[k])
);
const anyBackgroundEval = computed(
  () =>
    activeEvalDriveKeys.value.length > 0 ||
    Object.values(contextualScanningDrives.value).some(Boolean)
);
const anyDupScanning = computed(() => Object.values(dupScanningDrives.value).some(Boolean));
const backgroundEvalDriveKey = computed(
  () => activeEvalDriveKeys.value.find((k) => !isCleaner.value || k !== currentDriveKey.value) ?? null
);
const backgroundEvalProgress = computed(() =>
  backgroundEvalDriveKey.value ? evalProgressByDrive.value[backgroundEvalDriveKey.value] ?? null : null
);

function isDriveBusy(root: string): boolean {
  const key = driveKey(root);
  return (
    ((scanning.value || elevatingScan.value) && driveKey(scanningDrive.value) === key) ||
    Boolean(evaluatingDrives.value[key]) ||
    Boolean(contextualScanningDrives.value[key]) ||
    Boolean(dupScanningDrives.value[key])
  );
}

function registerVisitedDupDrive(root: string) {
  const key = driveKey(root);
  if (!visitedDupDrives.value.some((entry) => driveKey(entry) === key)) {
    visitedDupDrives.value = [...visitedDupDrives.value, root];
  }
}

function setDupScanning(root: string, active: boolean) {
  const key = driveKey(root);
  if (Boolean(dupScanningDrives.value[key]) === active) return;
  dupScanningDrives.value = { ...dupScanningDrives.value, [key]: active };
}

function clearSelection() {
  const key = currentDriveKey.value;
  const entry = planCache.value[key];
  if (!entry) return;
  planCache.value = {
    ...planCache.value,
    [key]: { ...entry, selectedPathKeys: new Set(), skippedPaths: [] },
  };
}

function volumeRootForKey(key: string): string {
  return (
    overview.value?.volumes.find((v) => driveKey(v.root) === key)?.root ??
    `${key.toUpperCase()}\\`
  );
}

function toggleShowAllPaths(ruleId: string) {
  const next = new Set(showAllPathsRuleIds.value);
  if (next.has(ruleId)) next.delete(ruleId);
  else next.add(ruleId);
  showAllPathsRuleIds.value = next;
}

function jumpToBackgroundEval(key: string) {
  selectedDrive.value = volumeRootForKey(key);
  switchCleanup("cleaner");
}

const exportingReport = ref(false);
const aiEndpoint = ref(readPref<string>("cleandisk.ai.endpoint", "https://api.deepseek.com"));
const aiModel = ref(readPref<string>("cleandisk.ai.model", "deepseek-chat"));
const aiKey = ref("");
watch(aiEndpoint, (value) => {
  try {
    localStorage.setItem("cleandisk.ai.endpoint", value);
  } catch {}
});
watch(aiModel, (value) => {
  try {
    localStorage.setItem("cleandisk.ai.model", value);
  } catch {}
});
const relocationSource = ref("");

let unlistenProgress: UnlistenFn | null = null;
let unlistenEvalProgress: UnlistenFn | null = null;
let unlistenUpdateProgress: UnlistenFn | null = null;
let mediaQuery: MediaQueryList | null = null;
const onMediaThemeChange = (e: MediaQueryListEvent) => {
  systemPrefersDark.value = e.matches;
};

const t = (zh: string, en: string) => (locale.value === "zh" ? zh : en);

watch(
  resolvedTheme,
  (val) => {
    document.documentElement.setAttribute("data-theme", val);
  },
  { immediate: true }
);
watch(
  themeMode,
  (val) => {
    try {
      localStorage.setItem("cleandisk.theme", val);
    } catch {}
  },
  { immediate: true }
);
watch(
  locale,
  (val) => {
    document.documentElement.lang = val === "zh" ? "zh-CN" : "en";
    try {
      localStorage.setItem("cleandisk.locale", val);
    } catch {}
    void invoke("set_tray_locale", { locale: val }).catch(() => {});
  },
  { immediate: true }
);
watch(
  minimizeToTray,
  (val) => {
    try {
      localStorage.setItem("cleandisk.window.minimizeToTray", String(val));
    } catch {}
    void invoke("set_minimize_to_tray", { enabled: val }).catch(() => {});
  },
  { immediate: true }
);
watch(scanSpeed, (val) => {
  try {
    localStorage.setItem("cleandisk.speed", val);
  } catch {}
});
watch(defaultTrack, (val) => {
  try {
    localStorage.setItem("cleandisk.track", val);
  } catch {}
});
watch(defaultCoolingHours, (val) => {
  try {
    localStorage.setItem("cleandisk.cooling", String(val));
  } catch {}
});
watch(autoCheckUpdates, (val) => {
  try {
    localStorage.setItem("cleandisk.update.autoCheck", String(val));
  } catch {}
});

async function checkForUpdates(silent = false) {
  if (checkingUpdate.value) return;
  checkingUpdate.value = true;
  if (!silent) updateError.value = "";
  try {
    const res = await invoke<UpdateCheckResult>("check_for_updates");
    updateInfo.value = res;
    updateError.value = "";
    try {
      localStorage.setItem("cleandisk.update.lastCheckedAt", String(Date.now()));
      localStorage.setItem("cleandisk.update.cachedResult", JSON.stringify(res));
    } catch {}
    if (res.status === "update_available" && res.latest_version) {
      pushToast(
        t(
          `发现新版本 v${res.latest_version}，点击侧栏「更新」即可下载`,
          `Update v${res.latest_version} available — click Update to download`
        ),
        "info",
        5000
      );
    }
  } catch (e) {
    if (!silent) updateError.value = String(e);
  } finally {
    checkingUpdate.value = false;
  }
}

async function handleUpdateAction() {
  if (downloadingUpdate.value) return;
  if (downloadedUpdate.value) {
    try {
      await invoke("launch_downloaded_update", {
        filePath: downloadedUpdate.value.file_path,
      });
    } catch (e) {
      pushToast(String(e), "error");
    }
    return;
  }
  const info = updateInfo.value;
  if (!info) return;
  if (!info.download_url) {
    try {
      await invoke("open_external_url", { url: info.release_url });
    } catch (e) {
      pushToast(String(e), "error");
    }
    return;
  }
  downloadingUpdate.value = true;
  updateDownloadPercent.value = 0;
  try {
    const saved = await invoke<DownloadedUpdate>("download_update_installer", {
      url: info.download_url,
      fileName: info.download_name,
      expectedSize: info.download_size,
    });
    downloadedUpdate.value = saved;
    updateDownloadPercent.value = 100;
    pushToast(
      t(
        `已下载 ${saved.file_name}，点击「安装」启动安装程序`,
        `Downloaded ${saved.file_name}. Click Install to launch.`
      ),
      "ok",
      5000
    );
  } catch (e) {
    updateDownloadPercent.value = null;
    pushToast(String(e), "error");
  } finally {
    downloadingUpdate.value = false;
  }
}

function syncBgClock() {
  const needClock = scanning.value || elevatingScan.value || anyBackgroundEval.value;
  if (needClock && bgClockTimer === null) {
    nowTick.value = performance.now();
    bgClockTimer = window.setInterval(() => {
      nowTick.value = performance.now();
    }, 100);
  } else if (!needClock && bgClockTimer !== null) {
    window.clearInterval(bgClockTimer);
    bgClockTimer = null;
  }
}

function stopBgClock() {
  if (bgClockTimer !== null) {
    window.clearInterval(bgClockTimer);
    bgClockTimer = null;
  }
}

const workspaces: Array<{ id: Workspace; icon: IconName; zh: string; en: string }> = [
  { id: "analysis", icon: "pie-chart", zh: "磁盘分析", en: "Analysis" },
  { id: "cleanup", icon: "broom", zh: "清理空间", en: "Cleanup" },
  { id: "recovery", icon: "history", zh: "恢复中心", en: "Recovery" },
  { id: "system", icon: "monitor", zh: "系统信息", en: "System" },
];
const cleanupViews: Array<{ id: CleanupView; zh: string; en: string }> = [
  { id: "cleaner", zh: "智能清理", en: "Smart clean" },
  { id: "specialists", zh: "专项清理", en: "Deep clean" },
  { id: "duplicates", zh: "重复文件", en: "Duplicates" },
  { id: "relocate", zh: "目录迁移", en: "Migration" },
];
const currentVolume = computed(
  () =>
    overview.value?.volumes.find(
      (v) => normalizePath(v.root) === normalizePath(selectedDrive.value)
    ) ?? null
);
const crossDriveFallback = computed(
  () =>
    overview.value?.volumes.find(
      (v) =>
        normalizePath(v.root) !== normalizePath(selectedDrive.value) && v.drive_type === "Fixed"
    )?.root ?? ""
);
const pageTitle = computed(() => {
  const current = workspaces.find((entry) => entry.id === workspace.value);
  return current ? t(current.zh, current.en) : "";
});
const isCleaner = computed(() => workspace.value === "cleanup" && cleanupView.value === "cleaner");
const evalPercent = computed(() => {
  const p = evalProgress.value;
  if (!p || p.total_rules <= 0) return null;
  return Math.min(100, Math.max(4, Math.round((p.checked_rules / p.total_rules) * 100)));
});
const evalStageIndex = computed(() => {
  const p = evalProgress.value;
  if (!p || p.total_rules <= 0) return 0;
  const ratio = p.checked_rules / p.total_rules;
  if (ratio < 0.15) return 0;
  if (ratio < 0.78) return 1;
  if (ratio < 1) return 2;
  return 3;
});
const evalSteps = [
  { id: "load", zh: "加载规则", en: "Load rules" },
  { id: "scan", zh: "检查安全目录", en: "Inspect paths" },
  { id: "sum", zh: "估算可释放", en: "Calculate size" },
  { id: "plan", zh: "生成方案", en: "Build plan" },
];

watch([workspace, cleanupView, selectedDrive, settingsOpen], () => {
  void nextTick(() => {
    if (workspaceScroll.value) workspaceScroll.value.scrollTop = 0;
  });
});

const allCandidates = computed<CandidateMatch[]>(() => {
  const base = planResp.value?.summary.candidates ?? [];
  const extra = contextualCandidates.value;
  if (!extra.length) return base;
  const byId = new Map<string, CandidateMatch>();
  for (const c of base) byId.set(c.rule_id, c);
  for (const c of extra) byId.set(c.rule_id, c);
  return Array.from(byId.values()).sort((a, b) => b.eligible_bytes - a.eligible_bytes);
});

const observedFolders = computed(() =>
  observedCleanupFolders(
    driveSnapshot.value,
    allCandidates.value,
    currentVolume.value?.is_system_drive
  )
);
const CLEANER_TIER_ORDER: RiskTier[] = ["L4", "L3", "L2", "L1"];

const tierFilterOptions = computed(() => {
  const counts = new Map<RiskTier, { count: number; bytes: number }>();
  for (const c of allCandidates.value) {
    const cur = counts.get(c.tier) ?? { count: 0, bytes: 0 };
    cur.count += 1;
    cur.bytes += c.eligible_bytes;
    counts.set(c.tier, cur);
  }
  return CLEANER_TIER_ORDER.flatMap((tier) => {
    const stat = counts.get(tier);
    if (!stat) return [];
    const meta = TIER_META[tier];
    return [
      {
        value: `tier:${tier}` as CleanerPreset,
        tier,
        count: stat.count,
        bytes: stat.bytes,
        labelZh: `${meta.labelZh} (${stat.count})`,
        labelEn: `${meta.labelEn} (${stat.count})`,
      },
    ];
  });
});

const categoryFilterOptions = computed(() => {
  const map = new Map<RuleCategory, { count: number; bytes: number }>();
  for (const c of allCandidates.value) {
    const cur = map.get(c.category) ?? { count: 0, bytes: 0 };
    cur.count += 1;
    cur.bytes += c.eligible_bytes;
    map.set(c.category, cur);
  }
  return [...map.entries()]
    .sort((a, b) => b[1].bytes - a[1].bytes)
    .map(([category, stat]) => {
      const label = CATEGORY_LABELS[category] ?? { zh: category, en: category };
      return {
        value: `cat:${category}` as CleanerPreset,
        category,
        count: stat.count,
        bytes: stat.bytes,
        labelZh: `${label.zh} (${stat.count})`,
        labelEn: `${label.en} (${stat.count})`,
      };
    });
});

const cleanerFilterGroups = computed<AppSelectGroup[]>(() => {
  const groups: AppSelectGroup[] = [
    {
      label: "",
      options: [
        {
          value: "all",
          label: t(`全部 (${allCandidates.value.length})`, `All (${allCandidates.value.length})`),
        },
      ],
    },
  ];
  if (tierFilterOptions.value.length) {
    groups.push({
      label: t("按风险等级", "Risk level"),
      options: tierFilterOptions.value.map((opt) => ({
        value: opt.value,
        label: locale.value === "zh" ? opt.labelZh : opt.labelEn,
        dotRisk: opt.tier,
      })),
    });
  }
  if (categoryFilterOptions.value.length) {
    groups.push({
      label: t("按分类", "Category"),
      options: categoryFilterOptions.value.map((opt) => ({
        value: opt.value,
        label: locale.value === "zh" ? opt.labelZh : opt.labelEn,
      })),
    });
  }
  return groups;
});

const l4CandidateCount = computed(
  () => allCandidates.value.filter((c) => c.tier === "L4" && isCleanupAction(c)).length
);
const l3CandidateCount = computed(
  () => allCandidates.value.filter((c) => c.tier === "L3" && isCleanupAction(c)).length
);
const specialCandidateCount = computed(
  () => allCandidates.value.filter((c) => c.tier === "L2" || c.tier === "L1").length
);

function toggleStatFilter(target: CleanerPreset) {
  cleanerPreset.value = cleanerPreset.value === target ? "all" : target;
}

watch(
  [allCandidates, cleanerPreset],
  () => {
    const current = cleanerPreset.value;
    if (current === "all" || current === "special" || !allCandidates.value.length) return;
    const valid =
      tierFilterOptions.value.some((o) => o.value === current) ||
      categoryFilterOptions.value.some((o) => o.value === current);
    if (!valid) {
      cleanerPreset.value = "all";
    }
  }
);

const filteredCandidates = computed(() => {
  const term = cleanupQuery.value.trim().toLowerCase();
  const preset = cleanerPreset.value;
  return allCandidates.value.filter((candidate) => {
    if (preset === "special" && candidate.tier !== "L2" && candidate.tier !== "L1") return false;
    if (preset.startsWith("tier:") && candidate.tier !== preset.slice(5)) return false;
    if (preset.startsWith("cat:") && candidate.category !== preset.slice(4)) return false;
    return (
      !term ||
      [candidate.name_zh, candidate.name_en, ...candidate.matched_paths].some((value) =>
        value.toLowerCase().includes(term)
      )
    );
  });
});

const selectedCandidatesList = computed(() => allCandidates.value.flatMap((candidate) => {
  const selected = selectCleanupPaths(candidate, (path) => isSelectedPath(candidate, path));
  return selected ? [selected] : [];
}));
const selectedPathCount = computed(() =>
  selectedCandidatesList.value.reduce((count, candidate) => count + candidate.matched_paths.length, 0)
);
const hiddenSelectionCount = computed(() => {
  const visibleRules = new Set(filteredCandidates.value.map((candidate) => candidate.rule_id));
  return selectedCandidatesList.value.reduce((count, candidate) =>
    visibleRules.has(candidate.rule_id) ? count : count + candidate.matched_paths.length, 0);
});
const approvalHiddenCount = ref(0);

const selectedBytesTotal = computed(() =>
  selectedCandidatesList.value.reduce((s, c) => s + c.eligible_bytes, 0)
);

const checkableAllCandidates = computed(() =>
  allCandidates.value.filter((c) => isCleanupAction(c) && selectablePathCount(c) > 0)
);
const checkableFilteredCandidates = computed(() =>
  filteredCandidates.value.filter((c) => isCleanupAction(c) && selectablePathCount(c) > 0)
);
const allFilteredSelected = computed(
  () =>
    checkableFilteredCandidates.value.length > 0 &&
    checkableFilteredCandidates.value.every(
      (c) => pathSelectionCount(c) === selectablePathCount(c)
    )
);
const specialAdvisoryBytes = computed(() =>
  allCandidates.value.reduce((sum, c) => (isCleanupAction(c) ? sum : sum + c.eligible_bytes), 0)
);

function selectAllFilteredCheckable(select: boolean) {
  const key = currentDriveKey.value;
  const entry = planCache.value[key];
  if (!entry) return;
  const nextKeys = new Set(entry.selectedPathKeys);
  const skipped = new Map(entry.skippedPaths.map((p) => [normalizePath(p), p]));
  for (const candidate of checkableFilteredCandidates.value) {
    for (const path of candidate.matched_paths) {
      if (isRetainedPath(path)) continue;
      const id = cleanupPathKey(candidate.rule_id, path);
      if (select) {
        nextKeys.add(id);
        skipped.delete(normalizePath(path));
      } else {
        nextKeys.delete(id);
        skipped.delete(normalizePath(path));
      }
    }
  }
  planCache.value = {
    ...planCache.value,
    [key]: { ...entry, selectedPathKeys: nextKeys, skippedPaths: [...skipped.values()] },
  };
}

type CandidateSpecialAction = {
  labelZh: string;
  labelEn: string;
  icon: IconName;
} & (
  | { tool: SpecialToolKind; audit?: never; vhdx?: never; run?: never }
  | { audit: AuditKind; tool?: never; vhdx?: never; run?: never }
  | { vhdx: true; tool?: never; audit?: never; run?: never }
  | { run: () => void; tool?: never; audit?: never; vhdx?: never }
);

function specialActionFor(candidate: CandidateMatch): CandidateSpecialAction | null {
  if (isCleanupAction(candidate)) return null;
  if (candidate.action === "os_api_dism") {
    return {
      labelZh: "DISM 清理",
      labelEn: "DISM clean",
      icon: "windows",
      tool: "dism",
    };
  }
  if (candidate.action === "os_api_cleanmgr") {
    return {
      labelZh: "磁盘清理",
      labelEn: "Disk Cleanup",
      icon: "windows",
      tool: "cleanmgr",
    };
  }
  if (candidate.action === "dehydrate_cloud") {
    return {
      labelZh: "释放空间",
      labelEn: "Free space",
      icon: "cloud",
      tool: "dehydrate",
    };
  }
  if (candidate.action === "relocate_recommend") {
    return {
      labelZh: "目录迁移",
      labelEn: "Migrate",
      icon: "move",
      run: () => {
        const first = candidate.matched_paths[0];
        if (first) prepareRelocationPath(first);
      },
    };
  }
  if (candidate.rule_id === "dev-wsl2-docker-vhdx") {
    return {
      labelZh: "磁盘压缩",
      labelEn: "Compact",
      icon: "zap",
      vhdx: true,
    };
  }
  if (candidate.rule_id === "win-installer-audit") {
    return {
      labelZh: "MSI 审计",
      labelEn: "MSI audit",
      icon: "shield",
      audit: "msi_audit",
    };
  }
  if (
    candidate.rule_id === "outlook-active-ost-guide" ||
    candidate.rule_id === "ms-wam-identity-audit"
  ) {
    return {
      labelZh: "账号审计",
      labelEn: "Account audit",
      icon: "shield",
      audit: "accounts_audit",
    };
  }
  if (candidate.rule_id === "chat-apps-in-app-only") {
    return {
      labelZh: "通讯专项",
      labelEn: "IM tools",
      icon: "link",
      run: () => switchCleanup("specialists"),
    };
  }
  return {
    labelZh: "打开目录",
    labelEn: "Reveal",
    icon: "folder",
    run: () => {
      const first = candidate.matched_paths[0];
      if (first) void revealInExplorer(first, locale.value);
    },
  };
}

function onSpecialActionCompleted(drive: string) {
  void refreshOverviewOnly();
  void runPlanEvaluation(drive, true);
}

const cleanupRows = computed(() => filteredCandidates.value.map((candidate) => ({
  candidate,
  action: specialActionFor(candidate),
  key: `${currentDriveKey.value}:${candidate.rule_id}`,
})));

const activeAiContext = computed<AiPageContext>(() => {
  const loc = locale.value;
  if (workspace.value === "analysis") {
    const vol = currentVolume.value;
    const snap = driveSnapshot.value;
    const diff = latestDiff.value;
    const summaryMetrics: AiContextMetric[] = [];
    const items: AiContextItem[] = [];
    const localMeta: Record<number, AiLocalItemMeta> = {};
    let id = 1;

    if (vol) {
      const usedPct = vol.total_bytes > 0 ? Math.round((vol.used_bytes / vol.total_bytes) * 100) : 0;
      const freePct = vol.total_bytes > 0 ? Math.round((vol.free_bytes / vol.total_bytes) * 100) : 0;
      const lowTag = freePct < 12 ? t(" · 偏低", " · low") : "";
      summaryMetrics.push(
        { key: t("卷类型", "Volume"), value: `${vol.is_system_drive ? t("系统盘", "System") : t("数据盘", "Data")} · ${vol.filesystem}` },
        { key: t("已用 / 总量", "Used / Total"), value: `${formatBytes(vol.used_bytes)} / ${formatBytes(vol.total_bytes)} (${usedPct}%)` },
        { key: t("可用空间", "Free"), value: `${formatBytes(vol.free_bytes)} (${freePct}%${lowTag})` }
      );
    }
    if (snap) {
      summaryMetrics.push(
        { key: t("文件 / 目录", "Files / Dirs"), value: `${snap.total_files.toLocaleString()} / ${snap.total_dirs.toLocaleString()}` },
        { key: t("已扫描实占", "Scanned"), value: formatBytes(snap.accounting.measured_ondisk_bytes) }
      );
      if (snap.accounting.ntfs_gap_bytes > 100 * 1024 * 1024) {
        summaryMetrics.push({
          key: t("卷差额 (NTFS 间隙)", "NTFS gap"),
          value: formatBytes(snap.accounting.ntfs_gap_bytes),
        });
      }
      if (snap.accounting.cloud_only_apparent_bytes > 0) {
        summaryMetrics.push({
          key: t("仅云端占位", "Cloud-only"),
          value: formatBytes(snap.accounting.cloud_only_apparent_bytes),
        });
      }
      if (snap.cloud_roots?.length) {
        const cloudFiles = snap.cloud_roots.reduce((s, r) => s + r.cloud_only_files, 0);
        const hydratedFiles = snap.cloud_roots.reduce((s, r) => s + r.local_hydrated_files, 0);
        if (cloudFiles > 0 || hydratedFiles > 0) {
          summaryMetrics.push({
            key: t("云同步文件", "Cloud sync files"),
            value: `${hydratedFiles.toLocaleString()} ${t("本地", "local")} / ${cloudFiles.toLocaleString()} ${t("仅云端", "cloud-only")}`,
          });
        }
      }
      if ((snap.accounting.elevatable_denied_dirs ?? 0) > 0) {
        const modeTag = snap.accounting.is_elevated
          ? t("已提权", "elevated")
          : t("标准权限", "standard");
        summaryMetrics.push({
          key: t("受限目录", "Restricted"),
          value: `${snap.accounting.elevatable_denied_dirs ?? 0} (${modeTag})`,
        });
      }
      if (planResp.value) {
        summaryMetrics.push({
          key: t("可清理 (L4 / L3)", "Reclaimable (L4 / L3)"),
          value: `${formatBytes(planResp.value.summary.total_reclaimable_l4_bytes)} / ${formatBytes(planResp.value.summary.total_reclaimable_l3_bytes)}`,
        });
      }
      const scannedBase = Math.max(0, snap.accounting.measured_ondisk_bytes);
      for (const cat of summarizeStorageCategories(snap)) {
        const itemId = id++;
        const label = loc === "zh" ? cat.labelZh : cat.labelEn;
        const pct = scannedBase > 0 ? ((cat.ondisk_bytes / scannedBase) * 100).toFixed(1) : null;
        items.push({
          id: itemId,
          label,
          category: "disk_category",
          size_mib: toMiB(cat.ondisk_bytes),
          count: cat.file_count,
          detail: pct ? `${pct}% of scanned` : undefined,
        });
        localMeta[itemId] = {
          title: label,
          subtitle: `${cat.file_count.toLocaleString()} ${t("个文件", "files")}`,
          metricText: formatBytes(cat.ondisk_bytes),
        };
      }
      // Aggregate large files strictly by extension (never send personal filenames or paths).
      const extMap = new Map<
        string,
        { bytes: number; maxBytes: number; count: number; cloudCount: number; samplePath: string; sampleName: string }
      >();
      for (const f of snap.top_large_files) {
        const ext = fileExtensionLabel(f.name, loc);
        const cur = extMap.get(ext);
        if (cur) {
          cur.bytes += f.ondisk_bytes;
          if (f.ondisk_bytes > cur.maxBytes) cur.maxBytes = f.ondisk_bytes;
          cur.count += 1;
          if (f.is_cloud_only) cur.cloudCount += 1;
        } else {
          extMap.set(ext, {
            bytes: f.ondisk_bytes,
            maxBytes: f.ondisk_bytes,
            count: 1,
            cloudCount: f.is_cloud_only ? 1 : 0,
            samplePath: f.path,
            sampleName: f.name,
          });
        }
      }
      const topExts = [...extMap.entries()]
        .sort((a, b) => b[1].bytes - a[1].bytes)
        .slice(0, 5);
      for (const [ext, info] of topExts) {
        const itemId = id++;
        const detailParts = [`max ${formatBytes(info.maxBytes)}`];
        if (info.cloudCount > 0) detailParts.push(`${info.cloudCount} cloud-only`);
        items.push({
          id: itemId,
          label: loc === "zh" ? `大文件类型 ${ext}` : `Large files ${ext}`,
          category: "large_file_ext",
          size_mib: toMiB(info.bytes),
          count: info.count,
          detail: detailParts.join(" · "),
        });
        localMeta[itemId] = {
          title: `${ext} (${info.count} ${t("个大文件", "files")})`,
          subtitle: info.sampleName,
          localPath: info.samplePath,
          metricText: formatBytes(info.bytes),
        };
      }
    }
    if (diff) {
      const tBase = Date.parse(diff.base_scanned_at);
      const tCurr = Date.parse(diff.current_scanned_at);
      if (Number.isFinite(tBase) && Number.isFinite(tCurr) && tCurr >= tBase) {
        const hours = Math.max(0.1, (tCurr - tBase) / 3_600_000);
        const spanText =
          hours < 48
            ? `${hours < 10 ? hours.toFixed(1) : Math.round(hours)}h`
            : `${(hours / 24).toFixed(1)}d`;
        summaryMetrics.push({
          key: t("快照变化", "Snapshot diff"),
          value: `${formatSignedBytes(diff.measured_ondisk_delta_bytes)} (${spanText})`,
        });
      }
      diff.top_growers?.slice(0, 4).forEach((g, idx) => {
        const itemId = id++;
        items.push({
          id: itemId,
          label: loc === "zh" ? `空间增长目录 #${idx + 1}` : `Growing folder #${idx + 1}`,
          category: "snapshot_growth",
          size_mib: toMiB(g.current_bytes),
          delta_mib: toSignedMiB(g.delta_bytes),
          risk_tag: g.risk_hint,
          detail: `${g.category_hint} · ${formatBytes(g.previous_bytes)} -> ${formatBytes(g.current_bytes)}`,
        });
        localMeta[itemId] = {
          title: g.path.split("\\").at(-1) || g.path,
          subtitle: g.path,
          localPath: g.path,
          metricText: `+${formatBytes(g.delta_bytes)}`,
        };
      });
      diff.top_shrinkers?.slice(0, 2).forEach((s, idx) => {
        const itemId = id++;
        items.push({
          id: itemId,
          label: loc === "zh" ? `空间减少目录 #${idx + 1}` : `Shrinking folder #${idx + 1}`,
          category: "snapshot_shrink",
          size_mib: toMiB(s.current_bytes),
          delta_mib: toSignedMiB(s.delta_bytes),
          detail: `${s.category_hint} · ${formatBytes(s.previous_bytes)} -> ${formatBytes(s.current_bytes)}`,
        });
        localMeta[itemId] = {
          title: s.path.split("\\").at(-1) || s.path,
          subtitle: s.path,
          localPath: s.path,
          metricText: formatSignedBytes(s.delta_bytes),
        };
      });
    }

    return {
      scope: "disk_analysis",
      scopeTitleZh: "磁盘分析",
      scopeTitleEn: "Disk analysis",
      scopeHintZh: "解读分类占用、大文件类型与快照增长趋势",
      scopeHintEn: "Interpret category distribution, large-file types & growth",
      emptyHintZh: "请先完成当前磁盘扫描后再运行 AI 分析。",
      emptyHintEn: "Scan this drive first to run AI analysis.",
      quickPromptsZh: [
        "主要空间被什么占用？",
        "优先清理哪些最安全、收益最高？",
        "为什么已扫描体积小于磁盘已用空间？",
        "近期异常增长可能来自哪里？",
        "大文件类型分布有什么优化建议？",
        "云同步占位和实际占用怎么区分？",
      ],
      quickPromptsEn: [
        "What uses the most space?",
        "Safest high-impact cleanup steps?",
        "Why is scanned size below used space?",
        "Where did recent growth come from?",
        "Any tips on large file types?",
        "Cloud-only vs on-disk usage?",
      ],
      fingerprint: `${currentDriveKey.value}:${snap?.id ?? "none"}:${diff?.current_snapshot_id ?? "none"}:${vol?.used_bytes ?? 0}:${planResp.value?.summary.total_reclaimable_l4_bytes ?? 0}:${loc}`,
      summaryMetrics: snap ? summaryMetrics : [],
      items,
      localMeta,
    };
  }

  if (workspace.value === "cleanup") {
    if (cleanupView.value === "cleaner") {
      const resp = planResp.value;
      const cands = allCandidates.value;
      const obs = observedFolders.value;
      const summaryMetrics: AiContextMetric[] = [];
      const items: AiContextItem[] = [];
      const localMeta: Record<number, AiLocalItemMeta> = {};
      let id = 1;

      if (resp) {
        const vol = currentVolume.value;
        if (vol) {
          const freePct = vol.total_bytes > 0 ? Math.round((vol.free_bytes / vol.total_bytes) * 100) : 0;
          summaryMetrics.push({
            key: t("当前可用", "Drive free"),
            value: `${formatBytes(vol.free_bytes)} (${freePct}%)`,
          });
        }
        const trackLabel =
          defaultTrack.value === "recycle_bin"
            ? t("系统回收站", "Recycle Bin")
            : defaultTrack.value === "same_volume"
              ? t("同盘隔离区", "Same-drive vault")
              : t("跨盘隔离区", "Cross-drive vault");
        summaryMetrics.push(
          { key: t("默认清理方式", "Clean track"), value: trackLabel },
          { key: t("低风险 (L4)", "Low-risk (L4)"), value: formatBytes(resp.summary.total_reclaimable_l4_bytes) },
          { key: t("开发缓存 (L3)", "Dev caches (L3)"), value: formatBytes(resp.summary.total_reclaimable_l3_bytes) },
          { key: t("命中规则", "Matched rules"), value: String(cands.length) }
        );
        if (resp.summary.total_special_l2_bytes > 0) {
          summaryMetrics.push({
            key: t("专项/需确认 (L2)", "Special (L2)"),
            value: formatBytes(resp.summary.total_special_l2_bytes),
          });
        }
        if (resp.summary.total_os_api_l1_bytes > 0) {
          summaryMetrics.push({
            key: t("系统维护 (L1)", "OS API (L1)"),
            value: formatBytes(resp.summary.total_os_api_l1_bytes),
          });
        }
        if (obs.length) {
          summaryMetrics.push({ key: t("待核查目录", "Clues"), value: String(obs.length) });
        }
      }
      for (const c of cands.slice(0, 12)) {
        const itemId = id++;
        const name = loc === "zh" ? c.name_zh : c.name_en;
        const closeHint = c.required_closed_processes?.length
          ? `close: ${c.required_closed_processes.join(", ")}`
          : "";
        items.push({
          id: itemId,
          label: name,
          category: c.category,
          size_mib: toMiB(c.eligible_bytes),
          count: c.eligible_files,
          age_days: c.min_age_days ?? undefined,
          risk_tag: `${c.tier}${c.opt_in_only ? "_opt_in" : ""}${c.need_admin ? "_admin" : ""}`,
          detail: [c.action, `rebuild:${c.rebuild_cost}`, `${c.matched_paths.length} dirs`, closeHint]
            .filter(Boolean)
            .join(" · "),
        });
        localMeta[itemId] = {
          title: name,
          subtitle: c.matched_paths[0],
          localPath: c.matched_paths[0],
          metricText: formatBytes(c.eligible_bytes),
        };
      }
      obs.slice(0, 6).forEach(({ node, signal }, idx) => {
        const itemId = id++;
        const sigLabel =
          signal === "cache"
            ? t("疑似缓存", "Possible cache")
            : signal === "logs"
              ? t("疑似日志", "Possible logs")
              : t("疑似崩溃报告", "Possible crash reports");
        const inAppData = /\\appdata\\(?:local|roaming|locallow)\\/.test(normalizePath(node.path));
        items.push({
          id: itemId,
          label: `${sigLabel} #${idx + 1}`,
          category: `unruled_${signal}`,
          size_mib: toMiB(node.ondisk_bytes),
          count: node.file_count,
          risk_tag: "review_clue",
          detail: inAppData ? "inside AppData" : "outside AppData",
        });
        localMeta[itemId] = {
          title: `${sigLabel} · ${node.name}`,
          subtitle: node.path,
          localPath: node.path,
          metricText: formatBytes(node.ondisk_bytes),
        };
      });

      return {
        scope: "smart_cleanup",
        scopeTitleZh: "智能清理",
        scopeTitleEn: "Smart cleanup",
        scopeHintZh: "排序清理优先级、提示需关闭进程并评估规则外目录",
        scopeHintEn: "Prioritize cleanup items, lock notes & unruled cache clues",
        emptyHintZh: "请先运行当前磁盘的清理分析。",
        emptyHintEn: "Run cleanup analysis on this drive first.",
        quickPromptsZh: [
          "哪些最安全且释放空间最多？",
          "清理前需要先关闭哪些软件？",
          "评估规则外的待核查目录",
          "哪些缓存清理后重建成本较高？",
          "当前清理方式与回收站策略怎么选？",
          "需要管理员权限的项目是否值得清？",
        ],
        quickPromptsEn: [
          "Safest high-impact items?",
          "Which apps to close first?",
          "Review unruled cache clues",
          "Which caches are costly to rebuild?",
          "Recycle Bin vs vault strategy?",
          "Are admin-required items worth it?",
        ],
        fingerprint: `${currentDriveKey.value}:${defaultTrack.value}:${cands.length}:${resp?.summary.total_reclaimable_l4_bytes ?? 0}:${resp?.summary.total_reclaimable_l3_bytes ?? 0}:${obs.length}:${loc}`,
        summaryMetrics,
        items,
        localMeta,
      };
    }

    if (cleanupView.value === "specialists") {
      const st = aiSpecialistsState.value;
      return {
        scope: "specialists",
        scopeTitleZh: "专项清理",
        scopeTitleEn: "Deep clean",
        scopeHintZh: "评估通讯存储与待复核软件残留目录",
        scopeHintEn: "Assess messaging storage & residual folders",
        emptyHintZh: "请先运行「扫描存储」或「软件残留清理」。",
        emptyHintEn: "Run storage scan or residual scan first.",
        quickPromptsZh: [
          "待复核软件残留怎么判断能否删？",
          "通讯附件与缓存如何安全减负？",
          "哪些项目优先清理收益最高？",
          "虚拟磁盘压缩前要注意什么？",
          "如何避免误删仍在使用的应用数据？",
        ],
        quickPromptsEn: [
          "How to verify review residuals?",
          "Safe way to trim messaging files?",
          "Highest-impact items to clean first?",
          "Checks before compacting VHDX?",
          "How to avoid removing active app data?",
        ],
        fingerprint: st?.fingerprint ?? "empty",
        summaryMetrics: st?.summaryMetrics ?? [],
        items: st?.items ?? [],
        localMeta: st?.localMeta ?? {},
      };
    }

    if (cleanupView.value === "duplicates") {
      const st = aiDuplicatesByDrive.value[currentDriveKey.value] ?? null;
      return {
        scope: "duplicates",
        scopeTitleZh: "重复文件",
        scopeTitleEn: "Duplicates",
        scopeHintZh: "基于扩展名与同盘属性给出保留与硬链接策略",
        scopeHintEn: "Keep policy & hardlink advice from file extensions only",
        emptyHintZh: "请先点击「开始扫描」或快捷预设。",
        emptyHintEn: "Run a duplicate scan first.",
        quickPromptsZh: [
          "硬链接合并还是移入隔离区？",
          "哪些文件类型的重复收益最高？",
          "硬链接合并有什么限制和风险？",
          "多份重复文件按什么原则保留？",
          "跨盘重复文件怎么处理更稳妥？",
        ],
        quickPromptsEn: [
          "Hardlink merge vs vault?",
          "Highest-impact duplicate types?",
          "Hardlink caveats and limits?",
          "Which copy should I keep?",
          "How to handle cross-drive duplicates?",
        ],
        fingerprint: st?.fingerprint ?? "empty",
        summaryMetrics: st?.summaryMetrics ?? [],
        items: st?.items ?? [],
        localMeta: st?.localMeta ?? {},
      };
    }

    const st = aiMigrationState.value;
    return {
      scope: "migration",
      scopeTitleZh: "目录迁移",
      scopeTitleEn: "Migration",
      scopeHintZh: "评估目录联接迁移兼容性与切换前注意事项",
      scopeHintEn: "Evaluate NTFS junction compatibility & switch precautions",
      emptyHintZh: "请先扫描磁盘获取候选大目录，或创建迁移任务。",
      emptyHintEn: "Scan the drive for candidates or create a migration task first.",
      quickPromptsZh: [
        "哪类大目录最适合迁移到其他盘？",
        "切换目录联接前需要检查什么？",
        "迁移后何时可以删除原盘备份？",
        "哪些目录不建议用联接迁移？",
        "目标盘空间是否充足、如何回滚？",
      ],
      quickPromptsEn: [
        "Best large folders to migrate?",
        "Checks before switching junction?",
        "When is it safe to remove backup?",
        "Which folders should not be migrated?",
        "Is target space sufficient & rollback?",
      ],
      fingerprint: st?.fingerprint ?? "empty",
      summaryMetrics: st?.summaryMetrics ?? [],
      items: st?.items ?? [],
      localMeta: st?.localMeta ?? {},
    };
  }

  // System workspace
  if (aiSystemSubTab.value === "startup") {
    const st = aiStartupState.value;
    return {
      scope: "startup",
      scopeTitleZh: "启动项",
      scopeTitleEn: "Startup",
      scopeHintZh: "识别常见自启动项用途并评估停用影响",
      scopeHintEn: "Identify startup entries & impact of disabling",
      emptyHintZh: "正在读取启动项列表，请稍候。",
      emptyHintEn: "Waiting for startup entries to load.",
      quickPromptsZh: [
        "哪些自启动项通常可以安全停用？",
        "哪些涉及驱动或安全不要关闭？",
        "开机变慢最可能受哪些项影响？",
        "停用后如需恢复该怎么操作？",
      ],
      quickPromptsEn: [
        "Which entries are safe to disable?",
        "Which driver/security items to keep?",
        "Biggest impact on boot time?",
        "How to restore if something breaks?",
      ],
      fingerprint: st?.fingerprint ?? "empty",
      summaryMetrics: st?.summaryMetrics ?? [],
      items: st?.items ?? [],
      localMeta: st?.localMeta ?? {},
    };
  }

  if (aiSystemSubTab.value === "device") {
    const st = aiDeviceState.value;
    return {
      scope: "device",
      scopeTitleZh: "设备配置",
      scopeTitleEn: "Device",
      scopeHintZh: "总结硬件配置均衡性与内存/存储/温度状态",
      scopeHintEn: "Summarize hardware balance, RAM, storage & thermals",
      emptyHintZh: "正在读取硬件信息，请稍候。",
      emptyHintEn: "Waiting for hardware info to load.",
      quickPromptsZh: [
        "整体硬件配置是否均衡？",
        "内存和硬盘目前有无瓶颈？",
        "磁盘温度与健康状态需要关注吗？",
        "如果考虑升级，优先升哪一项？",
      ],
      quickPromptsEn: [
        "Is the overall hardware balanced?",
        "Any RAM or storage bottlenecks?",
        "Disk temperature or health concerns?",
        "Best upgrade priority if needed?",
      ],
      fingerprint: st?.fingerprint ?? "empty",
      summaryMetrics: st?.summaryMetrics ?? [],
      items: st?.items ?? [],
      localMeta: st?.localMeta ?? {},
    };
  }

  const st = aiProcessesState.value;
  return {
    scope: "processes",
    scopeTitleZh: "运行进程",
    scopeTitleEn: "Processes",
    scopeHintZh: "解释当前高占用进程角色并提示核查步骤",
    scopeHintEn: "Explain top resource processes & safe check steps",
    emptyHintZh: "正在采集进程快照，请稍候。",
    emptyHintEn: "Waiting for process list to load.",
    quickPromptsZh: [
      "当前高占用进程分别是什么？",
      "有没有异常或可安全关闭的进程？",
      "哪些系统关键进程不要结束？",
      "如何排查持续高 CPU 或内存占用？",
    ],
    quickPromptsEn: [
      "What are the top resource processes?",
      "Anything unusual or safe to close?",
      "Which system processes must stay?",
      "How to investigate sustained load?",
    ],
    fingerprint: st?.fingerprint ?? "empty",
    summaryMetrics: st?.summaryMetrics ?? [],
    items: st?.items ?? [],
    localMeta: st?.localMeta ?? {},
  };
});

const activeAiCacheKey = computed(() =>
  workspace.value === "system"
    ? activeAiContext.value.scope
    : `${activeAiContext.value.scope}:${currentDriveKey.value}`
);

const activeAiHasCache = computed(() => Boolean(aiResultCache.value[activeAiCacheKey.value]));

function openAiSettingsFromDrawer() {
  aiDrawerOpen.value = false;
  openSettings("ai");
}

function locatePathFromAi(targetPath: string) {
  const clean = targetPath.trim();
  if (!clean) return;
  const volRoot =
    clean.length >= 2 && clean[1] === ":"
      ? `${clean.slice(0, 2).toUpperCase()}\\`
      : selectedDrive.value;
  const switchedDrive = normalizePath(selectedDrive.value) !== normalizePath(volRoot);
  if (switchedDrive) {
    selectedDrive.value = volRoot;
  }
  const snap = snapshotCache.value[driveKey(volRoot)]?.snapshot;
  const isKnownDir = snap?.dirs.some((d) => normalizePath(d.path) === normalizePath(clean));
  let folder = clean;
  if (!isKnownDir) {
    const pos = Math.max(clean.lastIndexOf("\\"), clean.lastIndexOf("/"));
    if (pos > 2) folder = clean.slice(0, pos);
    else if (pos === 2) folder = `${clean.slice(0, 2)}\\`;
  }
  folderSnapshot.value = null;
  aiDrawerOpen.value = false;
  switchWorkspace("analysis");
  if (switchedDrive) {
    void nextTick(() => {
      explorerPath.value = folder;
    });
  } else {
    explorerPath.value = folder;
  }
}

function openSettings(tab?: SettingsTab) {
  aiDrawerOpen.value = false;
  if (tab) settingsTab.value = tab;
  settingsOpen.value = true;
}

function closeSettings() {
  settingsOpen.value = false;
  void nextTick(() => settingsTrigger.value?.focus());
}

function switchWorkspace(view: Workspace) {
  workspace.value = view;
  if (view === "recovery") aiDrawerOpen.value = false;
  if (isCleaner.value) ensurePlanForDrive(selectedDrive.value);
  if (view === "cleanup" && cleanupView.value === "duplicates") {
    registerVisitedDupDrive(selectedDrive.value);
  }
}

function openRecovery(result: PlanExecutionResult) {
  recoverySection.value = result.track_mode === "recycle_bin" ? "recycle" : "vault";
  recoverySession.value = recoverySection.value === "vault" ? result.session_id : "";
  approvalPlan.value = null;
  if (approvalDrive.value) selectedDrive.value = approvalDrive.value;
  switchWorkspace("recovery");
}

function viewDiskUsage() {
  switchWorkspace("analysis");
  if (!driveSnapshot.value) void runReadOnlyScan();
}

function switchCleanup(view: CleanupView) {
  cleanupView.value = view;
  switchWorkspace("cleanup");
}

function openDuplicates(path: string) {
  const key = driveKey(selectedDrive.value);
  dupScopeByDrive.value = { ...dupScopeByDrive.value, [key]: path };
  registerVisitedDupDrive(selectedDrive.value);
  switchCleanup("duplicates");
}

function showFolder(node: DirNode) {
  folderSnapshot.value = null;
  explorerPath.value = node.parent_path ?? node.path;
  switchWorkspace("analysis");
}

function resetFolderScope() {
  folderSnapshot.value = null;
  explorerPath.value = selectedDrive.value;
}

async function refreshOverviewOnly() {
  try {
    overview.value = await invoke<SystemOverview>("get_system_overview");
  } catch (e) {
    pushToast(String(e), "error");
  }
}

async function loadInitial() {
  const initialDrive = selectedDrive.value;
  loadingOverview.value = true;
  const snapshotTask = loadDriveSnapshot(initialDrive);
  try {
    overview.value = await invoke<SystemOverview>("get_system_overview");
    if (
      overview.value.volumes.length > 0 &&
      !overview.value.volumes.some((v) => v.root === selectedDrive.value)
    ) {
      const sys =
        overview.value.volumes.find((v) => v.is_system_drive) ?? overview.value.volumes[0];
      selectedDrive.value = sys.root;
    }
  } catch (e) {
    pushToast(String(e), "error");
  } finally {
    loadingOverview.value = false;
  }

  await snapshotTask;
}

async function loadDriveSnapshot(root: string, force = false) {
  const key = driveKey(root);
  if (!force && snapshotCache.value[key]?.loaded) {
    return;
  }
  const request = (driveLoadSeq[key] = (driveLoadSeq[key] ?? 0) + 1);
  loadingSnapshots.value = { ...loadingSnapshots.value, [key]: true };
  try {
    const snap = await invoke<ScanSnapshot | null>("get_drive_snapshot", { rootPath: root });
    if (driveLoadSeq[key] !== request) return;
    snapshotCache.value = {
      ...snapshotCache.value,
      [key]: { snapshot: snap, diff: null, loaded: true },
    };
    const existingPlan = planCache.value[key];
    if (existingPlan && !existingPlan.snapshotId && snap) {
      planCache.value = {
        ...planCache.value,
        [key]: { ...existingPlan, snapshotId: snap.id },
      };
    }
    if (snap) void loadDriveDiff(root, snap.id);
  } catch (e) {
    if (driveLoadSeq[key] === request && currentDriveKey.value === key) {
      pushToast(String(e), "error");
    }
  } finally {
    if (driveLoadSeq[key] === request) {
      loadingSnapshots.value = { ...loadingSnapshots.value, [key]: false };
    }
  }
}

async function loadDriveDiff(root: string, snapshotId: string) {
  const key = driveKey(root);
  try {
    const diff = await invoke<SnapshotDiff | null>("get_drive_diff", { rootPath: root });
    const entry = snapshotCache.value[key];
    if (entry?.snapshot?.id === snapshotId && diff?.current_snapshot_id === snapshotId) {
      snapshotCache.value = {
        ...snapshotCache.value,
        [key]: { ...entry, diff },
      };
    }
  } catch (e) {
    if (snapshotCache.value[key]?.snapshot?.id === snapshotId && currentDriveKey.value === key) {
      pushToast(String(e), "error");
    }
  }
}

watch(selectedDrive, (root) => {
  folderSnapshot.value = null;
  explorerPath.value = root;
  cleanupQuery.value = "";
  relocationSource.value = "";
  void loadDriveSnapshot(root);
  if (isCleaner.value) ensurePlanForDrive(root);
  if (workspace.value === "cleanup" && cleanupView.value === "duplicates") {
    registerVisitedDupDrive(root);
  }
});

function acceptScan(res: ScanSnapshot, root: string, fullDrive: boolean) {
  const key = driveKey(root);
  const viewingSameDrive = currentDriveKey.value === key;
  if (!fullDrive) {
    if (viewingSameDrive) {
      folderSnapshot.value = res;
      explorerPath.value = res.root_path;
    }
    pushToast(
      t(
        `${res.root_path} 扫描完成 · ${res.total_files.toLocaleString()} 文件`,
        `Scanned ${res.root_path} · ${res.total_files.toLocaleString()} files`
      ),
      "ok"
    );
    return;
  }
  driveLoadSeq[key] = (driveLoadSeq[key] ?? 0) + 1;
  loadingSnapshots.value = { ...loadingSnapshots.value, [key]: false };
  snapshotCache.value = {
    ...snapshotCache.value,
    [key]: { snapshot: res, diff: null, loaded: true },
  };
  if (viewingSameDrive) {
    folderSnapshot.value = null;
    explorerPath.value = res.root_path;
    pushToast(
      t(
        `${res.root_path} 扫描完成 · ${res.total_files.toLocaleString()} 文件`,
        `Scanned ${res.root_path} · ${res.total_files.toLocaleString()} files`
      ),
      "ok"
    );
  } else {
    pushToast(
      t(
        `${root.replace("\\", "")} 盘后台扫描完成 · ${res.total_files.toLocaleString()} 文件`,
        `Background scan finished on ${root.replace("\\", "")} · ${res.total_files.toLocaleString()} files`
      ),
      "ok"
    );
  }
  void loadDriveDiff(root, res.id);
  if (isCleaner.value && viewingSameDrive) {
    ensurePlanForDrive(root);
  }
}

async function runReadOnlyScan(customPath?: string) {
  if (scanning.value || elevatingScan.value) return;
  const root = selectedDrive.value;
  const target = customPath?.trim() || root;
  const fullDrive = normalizePath(target) === normalizePath(root);
  scanning.value = true;
  cancellingScan.value = false;
  scanningDrive.value = root;
  scanProgress.value = null;
  scanStartedAt.value = performance.now();
  syncBgClock();
  try {
    const res = await invoke<ScanSnapshot>("start_scan", {
      request: {
        root_path: target,
        max_stored_depth: 5,
        save_snapshot: fullDrive,
        low_priority: scanSpeed.value === "balanced",
      },
    });
    acceptScan(res, root, fullDrive);
    await refreshOverviewOnly();
  } catch (e) {
    const msg = String(e);
    if (/cancel/i.test(msg)) {
      pushToast(t("已取消扫描", "Scan cancelled"), "info");
    } else {
      pushToast(msg, "error");
    }
  } finally {
    scanning.value = false;
    cancellingScan.value = false;
    scanningDrive.value = "";
    scanStartedAt.value = 0;
    syncBgClock();
  }
}

async function cancelActiveScan() {
  if (!scanning.value || cancellingScan.value) return;
  cancellingScan.value = true;
  try {
    await invoke<boolean>("cancel_scan");
  } catch (e) {
    pushToast(String(e), "error");
    cancellingScan.value = false;
  }
}

async function cancelPlanEvaluation(targetRoot?: string) {
  const root = targetRoot ?? selectedDrive.value;
  const key = driveKey(root);
  if (!evaluatingDrives.value[key] || cancellingEvalByDrive.value[key]) return;
  cancellingEvalByDrive.value = { ...cancellingEvalByDrive.value, [key]: true };
  try {
    await invoke<boolean>("cancel_cleanup_eval", { volumeFilter: root.slice(0, 2) });
  } catch (e) {
    pushToast(String(e), "error");
    const next = { ...cancellingEvalByDrive.value };
    delete next[key];
    cancellingEvalByDrive.value = next;
  }
}

/** Headless elevated worker via native UAC (never restarts WebView2, works with dual-account corporate UAC!). */
async function runElevatedScan(targetPath?: string) {
  if (scanning.value || elevatingScan.value) return;
  const root = selectedDrive.value;
  const target = targetPath?.trim() || root;
  const fullDrive = normalizePath(target) === normalizePath(root);
  elevatingScan.value = true;
  elevatingTarget.value = target;
  scanningDrive.value = root;
  scanProgress.value = null;
  scanStartedAt.value = performance.now();
  syncBgClock();
  try {
    const res = await invoke<ScanSnapshot>("scan_path_elevated", {
      targetPath: target,
      saveSnapshot: fullDrive,
      lowPriority: scanSpeed.value === "balanced",
    });
    acceptScan(res, root, fullDrive);
    await refreshOverviewOnly();
  } catch (e) {
    pushToast(String(e), "error");
  } finally {
    elevatingScan.value = false;
    elevatingTarget.value = "";
    scanningDrive.value = "";
    scanStartedAt.value = 0;
    syncBgClock();
  }
}

function ensurePlanForDrive(root: string) {
  const key = driveKey(root);
  if (evaluatingDrives.value[key]) return;
  const cached = planCache.value[key];
  const snapId = snapshotCache.value[key]?.snapshot?.id ?? null;
  if (cached) {
    if (!cached.snapshotId && snapId) {
      planCache.value = { ...planCache.value, [key]: { ...cached, snapshotId: snapId } };
      return;
    }
    if (!snapId || cached.snapshotId === snapId) {
      return;
    }
  }
  void runPlanEvaluation(root, true);
}

async function runPlanEvaluation(targetRoot?: string, force = true) {
  const root = targetRoot ?? selectedDrive.value;
  const key = driveKey(root);
  if (evaluatingDrives.value[key]) return;
  if (!force) {
    ensurePlanForDrive(root);
    return;
  }
  evaluatingDrives.value = { ...evaluatingDrives.value, [key]: true };
  evalProgressByDrive.value = { ...evalProgressByDrive.value, [key]: null };
  evalStartedAtByDrive.value = { ...evalStartedAtByDrive.value, [key]: performance.now() };
  syncBgClock();
  try {
    const plan = await invoke<PlanEvaluationResponse>("evaluate_cleanup_plan", {
      volumeFilter: root.slice(0, 2),
    });
    const prevEntry = planCache.value[key];
    const init = new Set<string>();
    for (const c of plan.summary.candidates) {
      if (!isCleanupAction(c)) continue;
      for (const path of c.matched_paths) {
        const pathKey = cleanupPathKey(c.rule_id, path);
        if (prevEntry ? prevEntry.selectedPathKeys.has(pathKey) : c.tier === "L4" && c.action === "quarantine" && !c.opt_in_only) {
          init.add(pathKey);
        }
      }
    }
    const nextPreset: CleanerPreset = prevEntry?.preset ?? presetByDrive.value[key] ?? "all";
    presetByDrive.value = { ...presetByDrive.value, [key]: nextPreset };
    contextualCandidatesByDrive.value = { ...contextualCandidatesByDrive.value, [key]: [] };
    planCache.value = {
      ...planCache.value,
      [key]: {
        planResp: plan,
        selectedPathKeys: init,
        skippedPaths: [],
        expandedRuleIds: prevEntry?.expandedRuleIds ?? new Set<string>(),
        preset: nextPreset,
        evaluatedAt: Date.now(),
        snapshotId: snapshotCache.value[key]?.snapshot?.id ?? null,
      },
    };
  } catch (e) {
    const msg = String(e);
    if (/cancel/i.test(msg)) {
      pushToast(
        t(`已取消 ${root.replace("\\", "")} 盘分析`, `Cancelled ${root.replace("\\", "")} analysis`),
        "info"
      );
    } else {
      pushToast(`${root.replace("\\", "")} · ${msg}`, "error");
    }
  } finally {
    const nextEval = { ...evaluatingDrives.value };
    delete nextEval[key];
    evaluatingDrives.value = nextEval;
    const nextCancel = { ...cancellingEvalByDrive.value };
    delete nextCancel[key];
    cancellingEvalByDrive.value = nextCancel;
    const nextStarted = { ...evalStartedAtByDrive.value };
    delete nextStarted[key];
    evalStartedAtByDrive.value = nextStarted;
    syncBgClock();
  }
}

async function runContextualDevScan() {
  const root = selectedDrive.value;
  const key = driveKey(root);
  const searchTarget = (contextualRootByDrive.value[key] ?? "").trim();
  if (!containsPath(root, searchTarget) || contextualScanningDrives.value[key]) return;
  contextualScanningDrives.value = { ...contextualScanningDrives.value, [key]: true };
  contextualStartedAtByDrive.value = {
    ...contextualStartedAtByDrive.value,
    [key]: performance.now(),
  };
  syncBgClock();
  try {
    const candidates = await invoke<CandidateMatch[]>("scan_contextual_dev_artifacts", {
      searchRoot: searchTarget,
      maxDepth: 6,
    });
    contextualCandidatesByDrive.value = {
      ...contextualCandidatesByDrive.value,
      [key]: candidates,
    };
    presetByDrive.value = { ...presetByDrive.value, [key]: "all" };
    const entry = planCache.value[key];
    if (entry) {
      planCache.value = { ...planCache.value, [key]: { ...entry, preset: "all" } };
    } else {
      planCache.value = {
        ...planCache.value,
        [key]: {
          planResp: {
            summary: {
              total_reclaimable_l4_bytes: 0,
              total_reclaimable_l3_bytes: 0,
              total_special_l2_bytes: 0,
              total_os_api_l1_bytes: 0,
              candidates: [],
            },
            plan: {
              generated_at: new Date().toISOString(),
              scan_stamp: "",
              approval_hash: "",
              plan_canonical: "",
              total_bytes: 0,
              actions_preview: [],
            },
            protected_installed_app_count: 0,
          },
          selectedPathKeys: new Set<string>(),
          skippedPaths: [],
          expandedRuleIds: new Set<string>(),
          preset: "all",
          evaluatedAt: Date.now(),
          snapshotId: snapshotCache.value[key]?.snapshot?.id ?? null,
        },
      };
    }
    const ctxBytes = candidates.reduce((s, c) => s + c.eligible_bytes, 0);
    pushToast(
      candidates.length
        ? t(
            `发现 ${candidates.length} 类构建缓存（${formatBytes(ctxBytes)}），可勾选清理`,
            `Found ${candidates.length} build cache groups (${formatBytes(ctxBytes)})`
          )
        : t("该目录下未发现超过阈值的过期构建缓存", "No stale build caches found in this folder"),
      candidates.length ? "ok" : "info"
    );
  } catch (e) {
    pushToast(String(e), "error");
  } finally {
    const nextCtx = { ...contextualScanningDrives.value };
    delete nextCtx[key];
    contextualScanningDrives.value = nextCtx;
    const nextStarted = { ...contextualStartedAtByDrive.value };
    delete nextStarted[key];
    contextualStartedAtByDrive.value = nextStarted;
    syncBgClock();
  }
}

function isRetainedPath(path: string): boolean {
  return retainedPaths.value.some((retained) => overlapsCleanupPath(path, retained));
}

function canSelectPath(path: string): boolean {
  if (isRetainedPath(path)) return false;
  const normalized = normalizePath(path);
  return !currentPlanEntry.value?.skippedPaths.some((skipped) =>
    normalizePath(skipped) !== normalized && overlapsCleanupPath(path, skipped));
}

function isSelectedPath(candidate: CandidateMatch, path: string): boolean {
  return isCleanupAction(candidate) && canSelectPath(path)
    && selectedPathKeys.value.has(cleanupPathKey(candidate.rule_id, path))
    && !currentPlanEntry.value?.skippedPaths.some((skipped) => normalizePath(skipped) === normalizePath(path));
}

function pathSelectionCount(candidate: CandidateMatch): number {
  return candidate.matched_paths.filter((path) => isSelectedPath(candidate, path)).length;
}

function selectablePathCount(candidate: CandidateMatch): number {
  return candidate.matched_paths.filter(canSelectPath).length;
}

function changePathSelection(candidate: CandidateMatch, paths: string[], selected: boolean) {
  if (!isCleanupAction(candidate)) return;
  const key = currentDriveKey.value;
  const entry = planCache.value[key];
  if (!entry) return;
  const selectedPathKeys = new Set(entry.selectedPathKeys);
  const skipped = new Map(entry.skippedPaths.map((path) => [normalizePath(path), path]));
  for (const path of paths.filter(canSelectPath)) {
    const id = cleanupPathKey(candidate.rule_id, path);
    if (selected) {
      selectedPathKeys.add(id);
      skipped.delete(normalizePath(path));
    } else {
      selectedPathKeys.delete(id);
      skipped.set(normalizePath(path), path);
    }
  }
  planCache.value = {
    ...planCache.value,
    [key]: { ...entry, selectedPathKeys, skippedPaths: [...skipped.values()] },
  };
}

function setPathRetention(path: string, retain: boolean) {
  const next = retainedPaths.value.filter((item) => normalizePath(item) !== normalizePath(path));
  if (retain) next.push(path);
  try {
    localStorage.setItem("cleandisk.cleanup.retainedPaths", JSON.stringify(next));
  } catch {
    pushToast(t("无法保存保留路径", "Could not save the retained path"), "error");
  }
  retainedPaths.value = next;
  if (!retain || !currentPlanEntry.value) return;
  const entry = currentPlanEntry.value;
  const selectedPathKeys = new Set(entry.selectedPathKeys);
  for (const candidate of allCandidates.value) {
    for (const candidatePath of candidate.matched_paths) {
      if (overlapsCleanupPath(candidatePath, path)) {
        selectedPathKeys.delete(cleanupPathKey(candidate.rule_id, candidatePath));
      }
    }
  }
  planCache.value = { ...planCache.value, [currentDriveKey.value]: { ...entry, selectedPathKeys } };
}

function toggleRuleExpand(ruleId: string) {
  const key = currentDriveKey.value;
  const entry = planCache.value[key];
  if (!entry) return;
  const next = new Set(entry.expandedRuleIds);
  if (next.has(ruleId)) next.delete(ruleId);
  else next.add(ruleId);
  planCache.value = { ...planCache.value, [key]: { ...entry, expandedRuleIds: next } };
}

async function openApprovalGate() {
  if (!selectedCandidatesList.value.length || buildingPlan.value || isEvaluatingCurrent.value) return;
  buildingPlan.value = true;
  approvalSource.value = "cleaner";
  approvalDrive.value = selectedDrive.value;
  const visibleRules = new Set(filteredCandidates.value.map((candidate) => candidate.rule_id));
  try {
    const plan = await invoke<CleanPlan>("build_custom_plan", {
      request: {
        selected_candidates: selectedCandidatesList.value,
        retained_paths: [...retainedPaths.value, ...(currentPlanEntry.value?.skippedPaths ?? [])],
      },
    });
    if (!plan.actions_preview.length) {
      pushToast(t("所选路径已被保护或无可执行操作", "The selected paths are protected or have no executable action"), "info");
      return;
    }
    approvalHiddenCount.value = plan.actions_preview.filter((action) => !visibleRules.has(action.rule_id)).length;
    approvalPlan.value = plan;
  } catch (e) {
    pushToast(String(e), "error");
  } finally {
    buildingPlan.value = false;
  }
}

async function openCustomApproval(
  candidates: CandidateMatch[],
  source: "im" | "large_files" | "observed",
  drive?: string
) {
  if (!candidates.length || buildingPlan.value) return;
  buildingPlan.value = true;
  approvalSource.value = source;
  approvalDrive.value = drive || selectedDrive.value;
  approvalHiddenCount.value = 0;
  try {
    const plan = await invoke<CleanPlan>("build_custom_plan", {
      request: {
        selected_candidates: candidates,
        retained_paths: source === "observed" ? retainedPaths.value : [],
      },
    });
    if (!plan.actions_preview.length) {
      pushToast(
        t(
          "所选路径命中安全保护规则或无可执行操作",
          "Selected paths are protected by safety rules or have no executable action"
        ),
        "info"
      );
      return;
    }
    approvalPlan.value = plan;
  } catch (e) {
    pushToast(String(e), "error");
  } finally {
    buildingPlan.value = false;
  }
}

function cleanObservedFolders(nodes: DirNode[]) {
  if (!nodes.length) return;
  const candidate: CandidateMatch = {
    rule_id: "user.reviewed_cache_folder",
    exclude_patterns: [],
    pack_id: "user-review",
    name_en: "Reviewed Cache & Log Folders",
    name_zh: "已核查缓存与日志目录",
    tier: "L3",
    category: "desktop_app",
    action: "quarantine",
    rebuild_cost: "instant",
    matched_paths: nodes.map((n) => n.path),
    matched_path_sizes: nodes.map((n) => n.ondisk_bytes),
    eligible_bytes: nodes.reduce((s, n) => s + n.ondisk_bytes, 0),
    eligible_files: nodes.reduce((s, n) => s + n.file_count, 0),
    min_age_minutes: null,
    min_age_days: null,
    need_admin: false,
    guard_eligible: false,
    opt_in_only: true,
    required_closed_processes: [],
    description_en: "User-reviewed cache/log folders routed through 6-gate safe cleanup.",
    description_zh: "人工复核后通过 6 闸门安全清理的缓存与日志目录。",
  };
  void openCustomApproval([candidate], "observed", selectedDrive.value);
}

function cleanLargeFiles(files: Array<{ path: string; ondisk_bytes: number }>) {
  if (!files.length) return;
  const candidate: CandidateMatch = {
    rule_id: "user.large_files",
    exclude_patterns: [],
    pack_id: "disk-analysis",
    name_en: "Selected Large Files",
    name_zh: "已选大文件",
    tier: "L5",
    category: "unknown_large",
    action: "quarantine",
    rebuild_cost: "irreversible",
    matched_paths: files.map((f) => f.path),
    matched_path_sizes: files.map((f) => f.ondisk_bytes),
    eligible_bytes: files.reduce((s, f) => s + f.ondisk_bytes, 0),
    eligible_files: files.length,
    min_age_minutes: null,
    min_age_days: null,
    need_admin: false,
    guard_eligible: false,
    opt_in_only: true,
    required_closed_processes: [],
    description_en: "User-selected large files moved via Recycle Bin or Quarantine Vault.",
    description_zh: "用户勾选的大文件，经由安全隔离区或回收站处理。",
  };
  void openCustomApproval([candidate], "large_files", selectedDrive.value);
}

function cleanImCache(payload: {
  label: string;
  dirs: string[];
  bytes: number;
  requiredProcesses: string[];
}) {
  if (!payload.dirs.length) return;
  const firstDrive =
    payload.dirs[0].length >= 2 && payload.dirs[0][1] === ":"
      ? `${payload.dirs[0].slice(0, 2).toUpperCase()}\\`
      : selectedDrive.value;
  const candidate: CandidateMatch = {
    rule_id: "im.pure_cache",
    exclude_patterns: [],
    pack_id: "im-specialist",
    name_en: `${payload.label} Runtime Cache`,
    name_zh: `${payload.label} 运行缓存`,
    tier: "L4",
    category: "desktop_app",
    action: "quarantine",
    rebuild_cost: "instant",
    matched_paths: payload.dirs,
    eligible_bytes: payload.bytes,
    eligible_files: 0,
    min_age_minutes: null,
    min_age_days: null,
    need_admin: false,
    guard_eligible: false,
    opt_in_only: false,
    required_closed_processes: payload.requiredProcesses,
    description_en: "Pure runtime cache and temp files; chat databases remain L0 protected.",
    description_zh: "纯运行缓存与临时目录，聊天记录库受 L0 永久保护。",
  };
  void openCustomApproval([candidate], "im", firstDrive);
}

function pruneLargeFilesFromCache(result: PlanExecutionResult, driveRoot: string) {
  if (result.dry_run || result.total_moved_items <= 0) return;
  const movedPaths = new Set(
    result.details
      .filter((d) => d.status === "queued" && d.moved_items > 0)
      .map((d) => normalizePath(d.path))
  );
  if (!movedPaths.size) return;
  const key = driveKey(driveRoot);
  const cached = snapshotCache.value[key];
  if (cached?.snapshot) {
    snapshotCache.value = {
      ...snapshotCache.value,
      [key]: {
        ...cached,
        snapshot: {
          ...cached.snapshot,
          top_large_files: cached.snapshot.top_large_files.filter(
            (f) => !movedPaths.has(normalizePath(f.path))
          ),
        },
      },
    };
  }
  if (folderSnapshot.value) {
    folderSnapshot.value = {
      ...folderSnapshot.value,
      top_large_files: folderSnapshot.value.top_large_files.filter(
        (f) => !movedPaths.has(normalizePath(f.path))
      ),
    };
  }
}

function onInlineLargeFileExecuted(result: PlanExecutionResult) {
  void refreshOverviewOnly();
  pruneLargeFilesFromCache(result, selectedDrive.value);
}

function onPlanExecuted(result: PlanExecutionResult) {
  const affected = approvalDrive.value || selectedDrive.value;
  void refreshOverviewOnly();
  if (approvalSource.value === "im") {
    imRefreshSeq.value += 1;
    return;
  }
  if (approvalSource.value === "large_files") {
    pruneLargeFilesFromCache(result, affected);
    return;
  }
  void runPlanEvaluation(affected, true);
}

async function exportReport(format: "md" | "json") {
  if (exportingReport.value) return;
  exportingReport.value = true;
  try {
    const outPath = await invoke<string>("export_diagnostic_report", { format });
    pushToast(t(`已保存报告：${outPath}`, `Saved report: ${outPath}`), "ok", 4800);
  } catch (e) {
    pushToast(String(e), "error");
  } finally {
    exportingReport.value = false;
  }
}

function prepareRelocationPath(targetPath: string) {
  const clean = targetPath.trim();
  if (!clean) return;
  const volRoot =
    clean.length >= 2 && clean[1] === ":"
      ? `${clean.slice(0, 2).toUpperCase()}\\`
      : selectedDrive.value;
  const switched = normalizePath(selectedDrive.value) !== normalizePath(volRoot);
  if (switched) {
    selectedDrive.value = volRoot;
  }
  switchCleanup("relocate");
  if (switched) {
    void nextTick(() => {
      relocationSource.value = clean;
    });
  } else {
    relocationSource.value = clean;
  }
}

function prepareRelocation(node: DirNode) {
  prepareRelocationPath(node.path);
}

function onKeydown(e: KeyboardEvent) {
  if (approvalPlan.value || vhdxDialogOpen.value || confirmState.value || document.querySelector(".cd-drawer-panel")) return;
  if ((e.ctrlKey || e.metaKey) && e.shiftKey && e.key.toLowerCase() === "a" && !settingsOpen.value && workspace.value !== "recovery") {
    e.preventDefault();
    aiDrawerOpen.value = !aiDrawerOpen.value;
    return;
  }
  if ((e.ctrlKey || e.metaKey) && e.key === ",") {
    e.preventDefault();
    if (settingsOpen.value) closeSettings();
    else openSettings();
  } else if (e.key === "Escape" && settingsOpen.value && !(e.target instanceof HTMLInputElement)) {
    closeSettings();
  }
}

onMounted(async () => {
  window.addEventListener("keydown", onKeydown);
  if (typeof window !== "undefined" && window.matchMedia) {
    mediaQuery = window.matchMedia("(prefers-color-scheme: dark)");
    systemPrefersDark.value = mediaQuery.matches;
    mediaQuery.addEventListener("change", onMediaThemeChange);
  }
  try {
    unlistenProgress = await listen<ScanProgress>("scan-progress", (ev) => {
      if (!cancellingScan.value) scanProgress.value = ev.payload;
    });
  } catch {}
  try {
    unlistenEvalProgress = await listen<CleanupEvalProgress>("cleanup-eval-progress", (ev) => {
      const payload = ev.payload;
      let key = payload.volume ? driveKey(payload.volume) : "";
      if (!key) {
        const active = Object.keys(evaluatingDrives.value).filter((k) => evaluatingDrives.value[k]);
        if (active.length === 1) key = active[0];
      }
      if (key && !cancellingEvalByDrive.value[key]) {
        evalProgressByDrive.value = { ...evalProgressByDrive.value, [key]: payload };
      }
    });
  } catch {}
  try {
    unlistenUpdateProgress = await listen<UpdateDownloadProgress>("update-download-progress", (ev) => {
      if (downloadingUpdate.value) {
        updateDownloadPercent.value = ev.payload.percent;
      }
    });
  } catch {}
  await loadInitial();
  try {
    appMeta.value = await invoke<AppMetadata>("get_app_metadata");
    if (updateInfo.value && updateInfo.value.current_version !== appMeta.value.version) {
      updateInfo.value = null;
      try {
        localStorage.removeItem("cleandisk.update.cachedResult");
      } catch {}
    }
  } catch {}
  if (autoCheckUpdates.value) {
    let lastChecked = 0;
    try {
      lastChecked = Number(localStorage.getItem("cleandisk.update.lastCheckedAt") || "0") || 0;
    } catch {}
    if (Date.now() - lastChecked >= UPDATE_CHECK_INTERVAL_MS) {
      updateIdleTimer = window.setTimeout(() => {
        updateIdleTimer = null;
        if (autoCheckUpdates.value) void checkForUpdates(true);
      }, 3500);
    }
  }
});

onUnmounted(() => {
  window.removeEventListener("keydown", onKeydown);
  mediaQuery?.removeEventListener("change", onMediaThemeChange);
  stopBgClock();
  if (updateIdleTimer !== null) window.clearTimeout(updateIdleTimer);
  unlistenProgress?.();
  unlistenEvalProgress?.();
  unlistenUpdateProgress?.();
});
</script>

<template>
  <div class="cd-app">
    <SettingsWorkspace
      v-if="settingsOpen"
      v-model:active-tab="settingsTab"
      v-model:locale="locale"
      v-model:theme="themeMode"
      v-model:scan-speed="scanSpeed"
      v-model:default-track="defaultTrack"
      v-model:default-cooling-hours="defaultCoolingHours"
      v-model:ai-endpoint="aiEndpoint"
      v-model:ai-model="aiModel"
      v-model:ai-key="aiKey"
      v-model:auto-check-updates="autoCheckUpdates"
      v-model:minimize-to-tray="minimizeToTray"
      :drive="selectedDrive"
      :volumes="overview?.volumes ?? []"
      :app-meta="appMeta"
      :update-info="updateInfo"
      :checking-update="checkingUpdate"
      :update-error="updateError"
      :downloading-update="downloadingUpdate"
      :update-download-percent="updateDownloadPercent"
      :downloaded-update="downloadedUpdate"
      @check-updates="checkForUpdates(false)"
      @download-update="handleUpdateAction"
      @close="closeSettings"
    />

    <div v-show="!settingsOpen" class="cd-shell" :data-collapsed="sidebarCollapsed" :data-workspace="workspace">
      <!-- Full-height Left Sidebar extending directly to top window edge -->
      <aside class="cd-sidebar">
        <div class="cd-sidebar-top" data-tauri-drag-region>
          <div v-if="!sidebarCollapsed" class="cd-brand" data-tauri-drag-region>
            <span class="cd-mark" role="img" aria-label="CleanDisk" data-tauri-drag-region>
              <Icon name="target" :size="19" />
            </span>
            <span class="cd-brand-name" data-tauri-drag-region>CleanDisk</span>
          </div>
          <button
            class="cd-button cd-button-icon cd-button-quiet cd-sidebar-toggle"
            :aria-expanded="!sidebarCollapsed"
            :title="sidebarCollapsed ? t('展开侧栏', 'Expand sidebar') : t('收起侧栏', 'Collapse sidebar')"
            :aria-label="sidebarCollapsed ? t('展开侧栏', 'Expand sidebar') : t('收起侧栏', 'Collapse sidebar')"
            @click="sidebarCollapsed = !sidebarCollapsed"
          >
            <Icon name="sidebar" :size="15" />
          </button>
        </div>

        <div class="cd-sidebar-body">
          <nav class="cd-nav-list" :aria-label="t('工作区', 'Workspaces')">
            <button
              v-for="entry in workspaces"
              :key="entry.id"
              class="cd-nav-item"
              :aria-current="workspace === entry.id ? 'page' : undefined"
              :title="sidebarCollapsed ? t(entry.zh, entry.en) : undefined"
              :aria-label="t(entry.zh, entry.en)"
              @click="switchWorkspace(entry.id)"
            >
              <Icon :name="entry.icon" :size="21" />
              <span v-if="!sidebarCollapsed">{{ t(entry.zh, entry.en) }}</span>
              <span
                v-if="
                  (entry.id === 'analysis' && (scanning || elevatingScan)) ||
                  (entry.id === 'cleanup' && (anyBackgroundEval || anyDupScanning))
                "
                class="cd-bg-dot"
                :title="t('运行中', 'Running')"
                aria-hidden="true"
              />
            </button>
          </nav>

          <div v-if="overview?.volumes.length" class="cd-drive-list">
            <h2 v-if="!sidebarCollapsed">{{ t("磁盘", "Drives") }}</h2>
            <button
              v-for="volume in overview.volumes"
              :key="volume.root"
              class="cd-drive"
              :aria-pressed="selectedDrive === volume.root"
              :data-low="volume.free_percent < 12"
              :disabled="buildingPlan"
              :title="`${volume.root.replace('\\', '')} · ${formatBytes(volume.free_bytes)} ${t('可用', 'free')}`"
              :aria-label="[volume.root.replace('\\', ''), volume.label, formatBytes(volume.free_bytes), t('可用', 'free')].filter(Boolean).join(' ')"
              @click="selectedDrive = volume.root"
              @contextmenu="openPathMenu($event, volume.root)"
            >
              <Icon name="hard-drive" :size="21" class="cd-drive-icon" />
              <span class="cd-drive-letter cd-code" aria-hidden="true">{{ volume.root.replace("\\", "") }}</span>
              <span v-if="!sidebarCollapsed" class="cd-drive-info">
                <span class="cd-drive-summary">
                  <strong class="truncate">{{ [volume.root.replace("\\", ""), volume.label || volume.filesystem].filter(Boolean).join(" ") }}</strong>
                  <small>({{ formatBytes(volume.total_bytes) }})</small>
                </span>
                <span class="cd-drive-track" aria-hidden="true">
                  <span :style="{ width: (volume.total_bytes > 0 ? Math.min(100, 100 * volume.used_bytes / volume.total_bytes) : 0) + '%' }" />
                </span>
              </span>
              <span
                v-if="isDriveBusy(volume.root)"
                class="cd-bg-dot"
                :title="t('扫描中', 'Busy')"
                aria-hidden="true"
              />
            </button>
          </div>
        </div>

        <div class="cd-sidebar-footer">
          <div class="cd-sidebar-footer-row" :data-has-update="updateInfo?.status === 'update_available'">
            <button
              ref="settingsTrigger"
              class="cd-nav-item cd-settings-btn"
              :title="sidebarCollapsed ? t('设置', 'Settings') : undefined"
              :aria-label="t('设置', 'Settings')"
              @click="openSettings()"
            >
              <Icon name="settings" :size="16" />
              <span v-if="!sidebarCollapsed">{{ t("设置", "Settings") }}</span>
              <kbd
                v-if="!sidebarCollapsed && updateInfo?.status !== 'update_available'"
                aria-hidden="true"
              >Ctrl ,</kbd>
            </button>
            <button
              v-if="updateInfo?.status === 'update_available'"
              type="button"
              class="cd-update-btn"
              :class="{ 'is-downloading': downloadingUpdate, 'is-ready': !!downloadedUpdate }"
              :style="
                downloadingUpdate
                  ? { '--cd-dl-pct': `${updateDownloadPercent ?? 14}%` }
                  : undefined
              "
              :disabled="downloadingUpdate"
              :title="
                downloadingUpdate
                  ? t(`正在下载 v${updateInfo.latest_version ?? ''} (${updateDownloadPercent ?? 0}%)`, `Downloading v${updateInfo.latest_version ?? ''}`)
                  : downloadedUpdate
                    ? t(`点击安装 ${downloadedUpdate.file_name}`, `Install ${downloadedUpdate.file_name}`)
                    : t(`下载新版本 v${updateInfo.latest_version ?? ''}`, `Download v${updateInfo.latest_version ?? ''}`)
              "
              :aria-label="
                downloadedUpdate
                  ? t('安装更新', 'Install update')
                  : t(`下载 v${updateInfo.latest_version ?? ''}`, `Download v${updateInfo.latest_version ?? ''}`)
              "
              @click="handleUpdateAction"
            >
              <span v-if="downloadingUpdate" class="cd-update-progress-fill" aria-hidden="true" />
              <span class="cd-update-btn-content">
                <Icon
                  :name="downloadedUpdate ? 'check' : downloadingUpdate ? 'download' : 'sparkles'"
                  :size="13"
                />
                <span v-if="!sidebarCollapsed">
                  {{
                    downloadingUpdate
                      ? updateDownloadPercent !== null
                        ? `${updateDownloadPercent}%`
                        : t("下载中", "Loading")
                      : downloadedUpdate
                        ? t("安装", "Install")
                        : t("更新", "Update")
                  }}
                </span>
              </span>
            </button>
          </div>
        </div>
      </aside>

      <!-- Main Pane -->
      <div class="cd-main">
        <header class="cd-page-header" :class="{ 'cd-analysis-header': workspace === 'analysis' }" data-tauri-drag-region>
          <div class="cd-page-title" data-tauri-drag-region>
            <h1 data-tauri-drag-region>{{ pageTitle }}</h1>
            <span v-if="workspace === 'analysis' && selectedDrive" class="cd-analysis-scope" data-tauri-drag-region>
              <Icon name="folder" :size="15" data-tauri-drag-region />
              <Icon name="chevron-right" :size="12" data-tauri-drag-region />
              <span class="truncate" data-tauri-drag-region>
                {{ [selectedDrive.replace("\\", ""), currentVolume?.label].filter(Boolean).join(" ") }}
              </span>
            </span>
            <span v-else-if="workspace === 'cleanup'" class="cd-scope cd-code" data-tauri-drag-region>
              {{ selectedDrive.replace("\\", "") }}
            </span>
          </div>

          <div class="cd-header-end">
            <div class="cd-control-row cd-page-actions">
              <button
                v-if="workspace !== 'recovery'"
                type="button"
                class="cd-button cd-button-outline cd-button-sm cd-ai-trigger"
                :data-active="aiDrawerOpen"
                :aria-expanded="aiDrawerOpen"
                :title="t('AI 分析 (Ctrl+Shift+A)', 'AI (Ctrl+Shift+A)')"
                @click="aiDrawerOpen = !aiDrawerOpen"
              >
                <Icon name="sparkles" :size="13" />
                <span>{{ t("AI 分析", "AI") }}</span>
                <span v-if="activeAiHasCache" class="cd-ai-ready-dot" aria-hidden="true" />
              </button>
              <template v-if="workspace === 'analysis'">
                <button
                  v-if="scanning"
                  type="button"
                  class="cd-button cd-button-outline cd-button-sm"
                  :disabled="cancellingScan"
                  @click="cancelActiveScan"
                >
                  <span v-if="cancellingScan" class="cd-spinner" aria-hidden="true" />
                  <Icon v-else name="x" :size="14" />
                  {{ cancellingScan ? t("取消中…", "Cancelling…") : t("取消扫描", "Cancel scan") }}
                </button>
                <template v-else>
                  <button
                    v-if="!overview?.is_elevated && currentVolume"
                    type="button"
                    class="cd-button cd-button-outline cd-button-sm cd-deep-scan-btn"
                    :disabled="elevatingScan"
                    :title="t('提权扫描受限系统目录', 'Elevated scan for restricted folders')"
                    @click="runElevatedScan()"
                  >
                    <span v-if="elevatingScan" class="cd-spinner" aria-hidden="true" />
                    <Icon v-else name="shield" :size="14" />
                    <span>{{ elevatingScan ? t("深度扫描中…", "Deep scanning…") : t("深度扫描", "Deep scan") }}</span>
                    <span
                      v-if="!elevatingScan && (driveSnapshot?.accounting.elevatable_denied_dirs ?? 0) > 0"
                      class="cd-deep-badge cd-code"
                    >
                      {{ driveSnapshot?.accounting.elevatable_denied_dirs }}
                    </span>
                  </button>
                  <button
                    type="button"
                    class="cd-button cd-button-primary cd-button-sm"
                    :disabled="elevatingScan || !currentVolume"
                    @click="runReadOnlyScan()"
                  >
                    <span v-if="loadingOverview && !currentVolume" class="cd-spinner cd-spinner-invert" aria-hidden="true" />
                    <Icon v-else :name="driveSnapshot ? 'refresh' : 'search'" :size="15" />
                    {{
                      loadingOverview && !currentVolume
                        ? t("加载磁盘…", "Loading drives…")
                        : driveSnapshot
                          ? t("重新扫描", "Rescan")
                          : t("开始扫描", "Scan")
                    }}
                  </button>
                </template>
              </template>
              <button
                v-else-if="isCleaner && isEvaluatingCurrent"
                type="button"
                class="cd-button cd-button-outline cd-button-sm"
                :disabled="isCancellingEvalCurrent"
                @click="cancelPlanEvaluation(selectedDrive)"
              >
                <span v-if="isCancellingEvalCurrent" class="cd-spinner" aria-hidden="true" />
                <Icon v-else name="x" :size="14" />
                {{ isCancellingEvalCurrent ? t("取消中…", "Cancelling…") : t("取消扫描", "Cancel") }}
              </button>
              <button
                v-else-if="isCleaner"
                type="button"
                class="cd-button cd-button-outline cd-button-sm"
                :disabled="buildingPlan"
                @click="runPlanEvaluation(selectedDrive, true)"
              >
                <Icon name="refresh" :size="14" />
                {{ planResp ? t("重新扫描", "Rescan") : t("开始扫描", "Scan") }}
              </button>
              <div
                v-else-if="workspace === 'system'"
                class="cd-segmented-export"
                role="group"
                :aria-label="t('导出诊断报告', 'Export diagnostic report')"
              >
                <span class="cd-seg-label">
                  <Icon name="download" :size="13" />
                  <span>{{ t("导出", "Export") }}</span>
                </span>
                <button
                  type="button"
                  class="cd-seg-btn"
                  :disabled="exportingReport"
                  :title="t('导出 Markdown 报告', 'Export Markdown report')"
                  @click="exportReport('md')"
                >
                  MD
                </button>
                <button
                  type="button"
                  class="cd-seg-btn"
                  :disabled="exportingReport"
                  :title="t('导出 JSON 报告', 'Export JSON report')"
                  @click="exportReport('json')"
                >
                  JSON
                </button>
              </div>
            </div>
            <span class="cd-header-sep" aria-hidden="true" />
            <WindowControls :locale="locale" :minimize-to-tray="minimizeToTray" />
          </div>
        </header>

        <!-- Background Live Scan Banner (only shown when browsing another drive or page) -->
        <div
          v-if="(scanning || elevatingScan) && !isScanningViewedDrive"
          class="cd-status-strip cd-status-strip-live"
          role="status"
        >
          <span class="cd-live-dot" aria-hidden="true" />
          <span class="font-medium shrink-0">
            {{
              cancellingScan
                ? t(`正在取消 ${scanningDrive.replace("\\", "")} 扫描…`, `Cancelling ${scanningDrive.replace("\\", "")}…`)
                : elevatingScan
                  ? t(`深度扫描 ${scanningDrive.replace("\\", "")}`, `Deep scan ${scanningDrive.replace("\\", "")}`)
                  : t(`后台扫描 ${scanningDrive.replace("\\", "")}`, `Scanning ${scanningDrive.replace("\\", "")}`)
            }}
          </span>
          <span
            v-if="(scanProgress?.current_path || (elevatingScan && elevatingTarget)) && !cancellingScan"
            class="cd-code truncate text-[11px]"
            :title="scanProgress?.current_path || elevatingTarget"
          >
            {{ scanProgress?.current_path || elevatingTarget }}
          </span>
          <strong class="cd-number cd-code ml-auto text-[11px] shrink-0">
            <template v-if="scanProgress">
              {{ scanProgress.scanned_files.toLocaleString() }} {{ t("文件", "files") }} ·
              {{ formatBytes(scanProgress.ondisk_bytes) }} ·
            </template>
            {{ ((scanProgress?.elapsed_ms ?? scanElapsedMs) / 1000).toFixed(1) }}s
          </strong>
          <button
            v-if="scanning"
            type="button"
            class="cd-strip-link shrink-0"
            :disabled="cancellingScan"
            @click="cancelActiveScan"
          >
            {{ cancellingScan ? t("取消中…", "Stopping…") : t("取消", "Cancel") }}
          </button>
          <span class="cd-status-beam" aria-hidden="true" />
        </div>

        <div
          v-else-if="backgroundEvalDriveKey"
          class="cd-status-strip cd-status-strip-live"
          role="status"
        >
          <span class="cd-live-dot" aria-hidden="true" />
          <span class="font-medium shrink-0">
            {{
              t(
                `后台分析 ${backgroundEvalDriveKey.toUpperCase()}`,
                `Analyzing ${backgroundEvalDriveKey.toUpperCase()}`
              )
            }}
          </span>
          <span
            v-if="backgroundEvalProgress && (backgroundEvalProgress.current_rule_zh || backgroundEvalProgress.current_rule_en)"
            class="truncate text-[11px]"
          >
            {{ locale === "zh" ? backgroundEvalProgress.current_rule_zh : backgroundEvalProgress.current_rule_en }}
          </span>
          <strong
            v-if="backgroundEvalProgress && backgroundEvalProgress.total_rules > 0"
            class="cd-number cd-code ml-auto text-[11px] shrink-0"
          >
            {{ backgroundEvalProgress.checked_rules }}/{{ backgroundEvalProgress.total_rules }}
          </strong>
          <button
            type="button"
            class="cd-strip-link shrink-0"
            :class="{ 'ml-auto': !(backgroundEvalProgress && backgroundEvalProgress.total_rules > 0) }"
            @click="jumpToBackgroundEval(backgroundEvalDriveKey)"
          >
            {{ t("查看", "View") }}
          </button>
          <span class="cd-status-beam" aria-hidden="true" />
        </div>

        <main
          ref="workspaceScroll"
          class="cd-main-scroll"
          :class="{ 'is-fit': workspace === 'analysis' }"
        >
          <div class="cd-workspace" :class="{ 'is-fit': workspace === 'analysis' }">
            <DiskAnalysis
              v-if="workspace === 'analysis'"
              v-model:path="explorerPath"
              :locale="locale"
              :theme="resolvedTheme"
              :drive="selectedDrive"
              :volume="currentVolume"
              :volumes="overview?.volumes ?? []"
              :default-track="defaultTrack"
              :default-cooling-hours="defaultCoolingHours"
              :drive-snapshot="driveSnapshot"
              :snapshot="snapshot"
              :diff="latestDiff"
              :initializing="loadingOverview"
              :loading="loadingSnapshot"
              :scanning="scanning || elevatingScan"
              :scanning-this-drive="isScanningViewedDrive"
              :elevating-this-drive="isScanningViewedDrive && elevatingScan"
              :elevating-target="isScanningViewedDrive ? elevatingTarget : ''"
              :cancelling-scan="cancellingScan"
              :scan-progress="isScanningViewedDrive ? scanProgress : null"
              :scan-elapsed-ms="scanElapsedMs"
              :folder-scoped="!!folderSnapshot"
              @scan="runReadOnlyScan"
              @elevate="runElevatedScan"
              @cancel-scan="cancelActiveScan"
              @reset-scope="resetFolderScope"
              @duplicates="openDuplicates"
              @relocate="prepareRelocation"
              @cleanup="switchCleanup('cleaner')"
              @clean-large-files="cleanLargeFiles"
              @large-file-executed="onInlineLargeFileExecuted"
              @open-recovery="openRecovery"
              @refresh-overview="refreshOverviewOnly"
              @open-vhdx="openVhdxDialog"
            />

            <template v-else-if="workspace === 'cleanup'">
              <nav class="cd-tabs cd-workspace-tabs" :aria-label="t('清理工具', 'Cleanup tools')">
                <button
                  v-for="view in cleanupViews"
                  :key="view.id"
                  :aria-pressed="cleanupView === view.id"
                  class="cd-tab-with-dot"
                  @click="switchCleanup(view.id)"
                >
                  <span>{{ t(view.zh, view.en) }}</span>
                  <span
                    v-if="
                      (view.id === 'cleaner' && anyBackgroundEval) ||
                      (view.id === 'duplicates' && anyDupScanning)
                    "
                    class="cd-bg-dot cd-bg-dot-inline"
                    aria-hidden="true"
                  />
                </button>
              </nav>

              <div v-if="cleanupView === 'cleaner'" class="cd-content-stack">
                <!-- Live Interactive Rule Analysis Panel -->
                <div
                  v-if="isEvaluatingCurrent"
                  class="cd-work-panel cd-work-panel-active"
                  role="status"
                >
                  <div class="cd-work-head">
                    <div class="cd-radar" aria-hidden="true">
                      <span class="cd-radar-ring" />
                      <span class="cd-radar-ring cd-radar-ring-delay" />
                      <span class="cd-radar-core">
                        <Icon name="sparkles" :size="15" class="cd-pulse-icon" />
                      </span>
                    </div>
                    <div class="min-w-0 flex-1">
                      <div class="cd-work-title">
                        {{
                          isCancellingEvalCurrent
                            ? t(`正在取消 ${selectedDrive.replace("\\", "")} 分析…`, `Cancelling ${selectedDrive.replace("\\", "")}…`)
                            : t(`正在分析 ${selectedDrive.replace("\\", "")} 可清理空间`, `Analyzing ${selectedDrive.replace("\\", "")}`)
                        }}
                      </div>
                      <div class="cd-work-sub truncate">
                        {{
                          isCancellingEvalCurrent
                            ? t("正在停止后台遍历", "Stopping traversal")
                            : evalProgress && (evalProgress.current_rule_zh || evalProgress.current_rule_en)
                              ? (locale === "zh" ? evalProgress.current_rule_zh : evalProgress.current_rule_en)
                              : t("加载规则与保护清单…", "Loading rules…")
                        }}
                      </div>
                    </div>
                    <span class="cd-work-timer cd-code">{{ (cleanupElapsedMs / 1000).toFixed(1) }}s</span>
                  </div>

                  <div class="cd-progress-track">
                    <div
                      class="cd-progress-fill"
                      :class="{ 'cd-progress-indeterminate': evalPercent === null }"
                      :style="evalPercent !== null ? { width: `${evalPercent}%` } : undefined"
                    />
                  </div>

                  <ol class="cd-stepper">
                    <li
                      v-for="(step, idx) in evalSteps"
                      :key="step.id"
                      :data-state="
                        idx < evalStageIndex ? 'done' : idx === evalStageIndex ? 'active' : 'todo'
                      "
                    >
                      <span class="cd-step-dot">
                        <Icon v-if="idx < evalStageIndex" name="check" :size="10" />
                        <span v-else>{{ idx + 1 }}</span>
                      </span>
                      <span>{{ t(step.zh, step.en) }}</span>
                    </li>
                  </ol>

                  <div v-if="evalProgress && evalProgress.total_rules > 0" class="cd-work-stats cd-code">
                    <span>
                      {{ t("规则进度", "Rules") }}
                      <strong>{{ evalProgress.checked_rules }}/{{ evalProgress.total_rules }}</strong>
                    </span>
                    <span>
                      {{ t("已命中", "Matched") }}
                      <strong>{{ evalProgress.matched_rules }} {{ t("项", "items") }}</strong>
                    </span>
                    <span>
                      {{ t("累计可释放", "Found") }}
                      <strong>{{ formatBytes(evalProgress.found_bytes) }}</strong>
                    </span>
                  </div>
                </div>

                <!-- Summary Stat Cards + Clean Filter Bar -->
                <div v-if="planResp" class="cleanup-overview">
                  <div class="cleanup-stat-grid" :data-cols="specialAdvisoryBytes > 0 ? 3 : 2">
                    <button
                      type="button"
                      class="cleanup-stat-card"
                      :data-active="cleanerPreset === 'tier:L4'"
                      @click="toggleStatFilter('tier:L4')"
                    >
                      <span class="cleanup-stat-head">
                        <span class="cd-risk-dot" data-risk="L4" aria-hidden="true" />
                        <span>{{ t("安全可清", "Safe to clean") }}</span>
                        <small v-if="l4CandidateCount" class="cd-code cd-muted ml-auto">{{ l4CandidateCount }}</small>
                      </span>
                      <strong class="cleanup-stat-val cd-number">{{ formatBytes(planResp.summary.total_reclaimable_l4_bytes) }}</strong>
                    </button>
                    <button
                      type="button"
                      class="cleanup-stat-card"
                      :data-active="cleanerPreset === 'tier:L3'"
                      @click="toggleStatFilter('tier:L3')"
                    >
                      <span class="cleanup-stat-head">
                        <span class="cd-risk-dot" data-risk="L3" aria-hidden="true" />
                        <span>{{ t("建议复核", "Review") }}</span>
                        <small v-if="l3CandidateCount" class="cd-code cd-muted ml-auto">{{ l3CandidateCount }}</small>
                      </span>
                      <strong class="cleanup-stat-val cd-number">{{ formatBytes(planResp.summary.total_reclaimable_l3_bytes) }}</strong>
                    </button>
                    <button
                      v-if="specialAdvisoryBytes > 0"
                      type="button"
                      class="cleanup-stat-card"
                      :data-active="cleanerPreset === 'special'"
                      @click="toggleStatFilter('special')"
                    >
                      <span class="cleanup-stat-head">
                        <span class="cd-risk-dot" data-risk="L2" aria-hidden="true" />
                        <span>{{ t("系统与专项", "System & tools") }}</span>
                        <small v-if="specialCandidateCount" class="cd-code cd-muted ml-auto">{{ specialCandidateCount }}</small>
                      </span>
                      <strong class="cleanup-stat-val cd-number">{{ formatBytes(specialAdvisoryBytes) }}</strong>
                    </button>
                  </div>

                  <div class="cleanup-toolbar">
                    <div class="cd-control-row min-w-0">
                      <AppSelect
                        v-model="cleanerPreset"
                        size="compact"
                        :groups="cleanerFilterGroups"
                        :aria-label="t('筛选范围', 'Filter scope')"
                        :title="t('按风险或分类筛选', 'Filter by risk or category')"
                      />
                      <label class="cd-search cd-search-sm">
                        <Icon name="search" :size="14" />
                        <input
                          v-model="cleanupQuery"
                          type="search"
                          :aria-label="t('筛选清理项', 'Filter items')"
                          :placeholder="t('筛选名称或路径', 'Filter name or path')"
                        />
                      </label>
                    </div>
                    <div class="cd-control-row shrink-0">
                      <button
                        type="button"
                        class="cd-button cd-button-sm"
                        :class="showProjectScanBar ? 'cd-button-outline' : 'cd-button-quiet'"
                        :aria-expanded="showProjectScanBar"
                        :title="t('扫描项目构建产物 (node_modules / target 等)', 'Scan project build artifacts')"
                        @click="showProjectScanBar = !showProjectScanBar"
                      >
                        <Icon name="folder" :size="13" />
                        {{ t("项目扫描", "Projects") }}
                      </button>
                      <button
                        v-if="checkableFilteredCandidates.length"
                        type="button"
                        class="cd-button cd-button-quiet cd-button-sm"
                        :disabled="buildingPlan || isEvaluatingCurrent"
                        @click="selectAllFilteredCheckable(!allFilteredSelected)"
                      >
                        {{
                          allFilteredSelected
                            ? t("取消全选", "Deselect all")
                            : t("全选", "Select all")
                        }}
                      </button>
                      <span
                        v-if="currentPlanEntry && !isEvaluatingCurrent"
                        class="cleanup-cache-meta cd-code"
                        :title="t('缓存时间，点击右上角重新扫描更新', 'Cached timestamp')"
                      >
                        {{ formatCacheTime(currentPlanEntry.evaluatedAt) }}
                      </span>
                    </div>
                  </div>
                </div>

                <form
                  v-if="showProjectScanBar || cleanerPreset === 'cat:dev_toolchain'"
                  class="cd-control-row"
                  @submit.prevent="runContextualDevScan"
                >
                  <label class="cd-inline-field flex-1 min-w-0">
                    <span class="whitespace-nowrap">{{ t("项目目录", "Project folder") }}</span>
                    <input
                      v-model="contextualRoot"
                      class="cd-field cd-code flex-1 min-w-0"
                      :placeholder="selectedDrive"
                    />
                  </label>
                  <button
                    class="cd-button cd-button-outline cd-button-sm"
                    :disabled="!containsPath(selectedDrive, contextualRoot) || isContextualCurrent || buildingPlan"
                  >
                    <span v-if="isContextualCurrent" class="cd-spinner" aria-hidden="true" />
                    {{
                      isContextualCurrent
                        ? `${t("扫描中", "Scanning")} ${(cleanupElapsedMs / 1000).toFixed(1)}s`
                        : t("扫描缓存", "Scan caches")
                    }}
                  </button>
                </form>

                <div v-if="isContextualCurrent" class="cd-work-strip" role="status">
                  <div class="flex items-center gap-2 text-xs">
                    <div class="cd-work-dots" aria-hidden="true"><span /><span /><span /></div>
                    <span class="font-medium truncate" style="color: var(--cd-ink)">
                      {{ t(`扫描构建缓存：${contextualRoot}`, `Scanning ${contextualRoot}`) }}
                    </span>
                    <span class="cd-code cd-muted ml-auto shrink-0">
                      {{ (cleanupElapsedMs / 1000).toFixed(1) }}s
                    </span>
                  </div>
                  <div class="cd-progress-track cd-progress-track-thin">
                    <div class="cd-progress-fill cd-progress-indeterminate" />
                  </div>
                </div>

                <!-- Staggered skeleton rows while initial evaluation runs -->
                <div
                  v-if="isEvaluatingCurrent && !filteredCandidates.length"
                  class="cleanup-skeleton-list"
                  aria-hidden="true"
                >
                  <div v-for="n in 5" :key="n" class="cleanup-skeleton-row">
                    <span class="cd-skeleton-wave h-4 w-4 rounded" :style="{ animationDelay: `${n * 80}ms` }" />
                    <span class="flex-1 space-y-1.5">
                      <span
                        class="cd-skeleton-wave block h-3"
                        :style="{ width: `${28 + ((n * 11) % 24)}%`, animationDelay: `${n * 80}ms` }"
                      />
                      <span
                        class="cd-skeleton-wave block h-2.5"
                        :style="{ width: `${46 + ((n * 13) % 28)}%`, animationDelay: `${n * 80 + 40}ms` }"
                      />
                    </span>
                    <span
                      class="cd-skeleton-wave h-3.5 w-16"
                      :style="{ animationDelay: `${n * 80 + 60}ms` }"
                    />
                  </div>
                </div>

                <div v-else-if="!filteredCandidates.length" class="cd-empty" role="status">
                  <span>{{ planResp?.summary.candidates.length
                    ? t("无匹配项", "No matching items")
                    : planResp
                      ? t(`${selectedDrive} 未发现规则清理候选`, `No rule-based cleanup candidates on ${selectedDrive}`)
                      : t("暂无分析结果", "No results yet") }}</span>
                  <button v-if="planResp && !planResp.summary.candidates.length" class="cd-button cd-button-quiet"
                    :disabled="loadingSnapshot"
                    @click="viewDiskUsage">
                    {{ t("磁盘分析", "Disk analysis") }}
                  </button>
                </div>

                <div v-else class="cleanup-list">
                  <div
                    v-for="{ candidate, action, key } in cleanupRows"
                    :key="key"
                    class="cleanup-item"
                  >
                    <div class="cleanup-row">
                      <input
                        v-if="isCleanupAction(candidate)"
                        type="checkbox"
                        :aria-label="locale === 'zh' ? candidate.name_zh : candidate.name_en"
                        :disabled="!selectablePathCount(candidate)"
                        :checked="pathSelectionCount(candidate) > 0 && pathSelectionCount(candidate) === selectablePathCount(candidate)"
                        :indeterminate="pathSelectionCount(candidate) > 0 && pathSelectionCount(candidate) < selectablePathCount(candidate)"
                        @change="changePathSelection(candidate, candidate.matched_paths, ($event.target as HTMLInputElement).checked)"
                      />
                      <span
                        v-else
                        class="cleanup-action-glyph"
                        :style="{ color: TIER_META[candidate.tier].inkVar }"
                        aria-hidden="true"
                      >
                        <Icon :name="action?.icon ?? 'info'" :size="14" />
                      </span>
                      <button
                        class="cleanup-disclosure"
                        :aria-expanded="expandedRuleIds.has(candidate.rule_id)"
                        :aria-controls="(action && !action.run) || expandedRuleIds.has(candidate.rule_id) ? `cleanup-detail-${candidate.rule_id}` : undefined"
                        @click="toggleRuleExpand(candidate.rule_id)"
                      >
                        <span class="min-w-0">
                          <strong class="block truncate">
                            {{ locale === "zh" ? candidate.name_zh : candidate.name_en }}
                          </strong>
                          <small class="block truncate">
                            {{ locale === "zh" ? candidate.description_zh : candidate.description_en }}
                          </small>
                        </span>
                        <span class="cleanup-row-end">
                          <span
                            class="cd-risk-tag"
                            :data-risk="candidate.tier"
                            :title="`${candidate.tier} · ${locale === 'zh' ? TIER_META[candidate.tier].descZh : TIER_META[candidate.tier].descEn}`"
                          >
                            <span class="cd-risk-dot" :data-risk="candidate.tier" aria-hidden="true" />
                            <span>
                              {{
                                locale === "zh"
                                  ? TIER_META[candidate.tier].labelZh
                                  : TIER_META[candidate.tier].labelEn
                              }}
                            </span>
                          </span>
                          <strong class="cd-number cleanup-row-size">{{ formatBytes(candidate.eligible_bytes) }}</strong>
                          <Icon
                            :name="expandedRuleIds.has(candidate.rule_id) ? 'chevron-down' : 'chevron-right'"
                            :size="14"
                          />
                        </span>
                      </button>
                      <button
                        v-if="action"
                        type="button"
                        class="cd-button cd-button-outline cd-button-xs cleanup-row-action"
                        :aria-expanded="action.run ? undefined : expandedRuleIds.has(candidate.rule_id)"
                        :aria-controls="action.run ? undefined : `cleanup-detail-${candidate.rule_id}`"
                        :aria-label="specialToolStatus[key] ? `${t(action.labelZh, action.labelEn)} · ${specialToolStatus[key]}` : undefined"
                        @click="action.run ? action.run() : toggleRuleExpand(candidate.rule_id)"
                      >
                        <Icon :name="action.icon" :size="12" />
                        <span>{{ specialToolStatus[key] || t(action.labelZh, action.labelEn) }}</span>
                      </button>
                    </div>
                    <div
                      v-if="action?.tool || action?.audit || action?.vhdx"
                      v-show="expandedRuleIds.has(candidate.rule_id)"
                      :id="`cleanup-detail-${candidate.rule_id}`"
                      class="cleanup-inline-panel"
                    >
                      <SpecialCleanupPanel
                        v-if="action.tool"
                        v-model:status="specialToolStatus[key]"
                        :kind="action.tool"
                        :candidate="candidate"
                        :drive="selectedDrive"
                        :open="expandedRuleIds.has(candidate.rule_id)"
                        :locale="locale"
                        :refresh-after-run="refreshOverviewOnly"
                      />
                      <VhdxCompactPanel
                        v-else-if="action.vhdx"
                        v-model:status="specialToolStatus[key]"
                        :open="expandedRuleIds.has(candidate.rule_id)"
                        :drive="selectedDrive"
                        :locale="locale"
                        inline
                        :refresh-after-run="refreshOverviewOnly"
                      />
                      <SpecialCleanupDialog
                        v-else-if="action.audit"
                        :kind="action.audit"
                        :open="expandedRuleIds.has(candidate.rule_id)"
                        :locale="locale"
                        @completed="onSpecialActionCompleted(selectedDrive)"
                      />
                    </div>
                    <div v-else-if="expandedRuleIds.has(candidate.rule_id)" :id="`cleanup-detail-${candidate.rule_id}`" class="cleanup-paths">
                      <div class="cd-control-row justify-between flex-wrap gap-2">
                        <span class="cleanup-paths-meta">
                          {{ candidate.matched_paths.length }} {{ t("个目录", "folders") }} ·
                          {{ candidate.eligible_files.toLocaleString() }} {{ t("个文件", "files") }}
                          <template v-if="candidate.required_closed_processes?.length">
                            · {{ t("需关闭", "Close first") }}: {{ candidate.required_closed_processes.join(", ") }}
                          </template>
                        </span>
                      </div>
                      <div
                        v-for="(path, idx) in (
                          showAllPathsRuleIds.has(candidate.rule_id)
                            ? candidate.matched_paths
                            : candidate.matched_paths.slice(0, 12)
                        )"
                        :key="path"
                        class="cleanup-path-row"
                        @contextmenu="openPathMenu($event, path)"
                      >
                        <label class="cd-inline-field min-w-0">
                          <input v-if="isCleanupAction(candidate)" type="checkbox" :checked="isSelectedPath(candidate, path)"
                            :disabled="!canSelectPath(path)"
                            :aria-label="t(`处理 ${path}`, `Process ${path}`)"
                            @change="changePathSelection(candidate, [path], ($event.target as HTMLInputElement).checked)" />
                          <span class="cd-path truncate" :title="path">{{ path }}</span>
                        </label>
                        <div class="flex items-center gap-2 shrink-0">
                          <span class="cd-number cd-code">{{ formatBytes(cleanupPathBytes(candidate, idx)) }}</span>
                          <span v-if="isRetainedPath(path)" class="cd-muted">{{ t("已保留", "Retained") }}</span>
                          <span v-else-if="!canSelectPath(path)" class="cd-muted">{{ t("与跳过路径重叠", "Overlaps skipped path") }}</span>
                          <button v-else-if="isCleanupAction(candidate)" type="button" class="cd-button cd-button-quiet cd-button-xs"
                            :aria-label="t(`始终保留 ${path}`, `Always keep ${path}`)"
                            @click="setPathRetention(path, true)">{{ t("始终保留", "Always keep") }}</button>
                          <button v-else-if="candidate.action === 'relocate_recommend'" type="button" class="cd-button cd-button-quiet cd-button-xs"
                            @click="prepareRelocationPath(path)">{{ t("迁移", "Migrate") }}</button>
                          <button v-else type="button" class="cd-button cd-button-quiet cd-button-xs"
                            @click="revealInExplorer(path, locale)">{{ t("打开", "Reveal") }}</button>
                        </div>
                      </div>
                      <button
                        v-if="candidate.matched_paths.length > 12"
                        type="button"
                        class="ai-text-link justify-self-start"
                        @click="toggleShowAllPaths(candidate.rule_id)"
                      >
                        {{
                          showAllPathsRuleIds.has(candidate.rule_id)
                            ? t("收起路径", "Show fewer")
                            : t(`展开全部 ${candidate.matched_paths.length} 个目录`, `Show all ${candidate.matched_paths.length} folders`)
                        }}
                      </button>
                    </div>
                  </div>
                </div>

                <details v-if="retainedPathsOnDrive.length" class="cleanup-retained">
                  <summary>{{ t("已保留路径", "Retained paths") }} · {{ retainedPathsOnDrive.length }}</summary>
                  <div v-for="path in retainedPathsOnDrive" :key="path" class="cleanup-path-row">
                    <span class="cd-path break-all">{{ path }}</span>
                    <button type="button" class="cd-button cd-button-quiet cd-button-xs" @click="setPathRetention(path, false)">
                      {{ t("取消保留", "Stop keeping") }}
                    </button>
                  </div>
                </details>

                <AiCleanupReview v-if="driveSnapshot && planResp && observedFolders.length"
                  :key="selectedDrive"
                  :locale="locale"
                  :folders="observedFolders"
                  :endpoint="aiEndpoint"
                  :model="aiModel"
                  :api-key="aiKey"
                  @configure="openSettings('ai')"
                  @locate="showFolder"
                  @clean-folders="cleanObservedFolders"
                />
              </div>

              <OrphansImPanel
                v-else-if="cleanupView === 'specialists'"
                :locale="locale"
                :volumes="overview?.volumes ?? []"
                :default-track="defaultTrack"
                :default-cooling-hours="defaultCoolingHours"
                :cross-drive-fallback="crossDriveFallback"
                :refresh-seq="imRefreshSeq"
                @open-im-duplicates="openImDuplicatesPreset"
                @open-vhdx-modal="openVhdxDialog"
                @clean-im-cache="cleanImCache"
                @relocate-path="prepareRelocationPath"
                @open-recovery="openRecovery"
                @refresh-overview="refreshOverviewOnly"
              />

              <RelocatePanel
                v-else-if="cleanupView === 'relocate'"
                :key="selectedDrive"
                :locale="locale"
                :snapshot="driveSnapshot"
                :volumes="overview?.volumes ?? []"
                :source="relocationSource"
              />
            </template>

            <template v-else-if="workspace === 'recovery' && !settingsOpen">
              <nav class="cd-tabs cd-workspace-tabs" :aria-label="t('恢复方式', 'Restore options')">
                <button type="button" :aria-pressed="recoverySection === 'vault'" @click="recoverySection = 'vault'">
                  {{ t("隔离区", "Vault") }}
                </button>
                <button type="button" :aria-pressed="recoverySection === 'recycle'" @click="recoverySection = 'recycle'">
                  {{ t("回收站", "Recycle Bin") }}
                </button>
              </nav>
              <VaultRecyclePanel :section="recoverySection" :locale="locale" :drive="selectedDrive"
                :volumes="overview?.volumes ?? []" :initial-session-id="recoverySession" />
            </template>
            <SystemPanel v-else-if="workspace === 'system' && !settingsOpen" :locale="locale" />

            <!-- Keep visited DuplicatesPanel instances alive so background scans survive tab/page switches -->
            <DuplicatesPanel
              v-for="dupDrive in visitedDupDrives"
              :key="driveKey(dupDrive)"
              v-show="workspace === 'cleanup' && cleanupView === 'duplicates' && driveKey(dupDrive) === currentDriveKey"
              :locale="locale"
              :scan-speed="scanSpeed"
              :default-track="defaultTrack"
              :default-cooling-hours="defaultCoolingHours"
              :drive="dupDrive"
              :volumes="overview?.volumes ?? []"
              :initial-path="dupScopeByDrive[driveKey(dupDrive)] ?? ''"
              :cross-drive-fallback="crossDriveFallback"
              :im-preset-seq="driveKey(dupDrive) === currentDriveKey ? imPresetSeq : 0"
              @scanning-change="setDupScanning(dupDrive, $event)"
            />
          </div>
        </main>

        <div v-if="isCleaner && (selectedCandidatesList.length || checkableAllCandidates.length)" class="cd-action-bar">
          <span v-if="selectedCandidatesList.length">
            {{ t("已选", "Selected") }} {{ selectedPathCount }} {{ t("个路径", "paths") }}
            <strong class="cd-number ml-2">{{ formatBytes(selectedBytesTotal) }}</strong>
            <small v-if="hiddenSelectionCount" class="cd-muted ml-2" role="status">
              {{ t(`含 ${hiddenSelectionCount} 个筛选外路径`, `Includes ${hiddenSelectionCount} filtered-out paths`) }}
            </small>
          </span>
          <span v-else class="cd-muted">
            {{
              t(
                `共 ${checkableAllCandidates.length} 类可清理项，勾选后执行清理`,
                `${checkableAllCandidates.length} cleanable categories — select items to clean`
              )
            }}
          </span>
          <div class="cd-control-row">
            <button
              v-if="selectedCandidatesList.length"
              class="cd-button cd-button-quiet cd-button-sm"
              :disabled="buildingPlan"
              @click="clearSelection"
            >
              {{ t("清空选择", "Clear") }}
            </button>
              <button
                v-else-if="checkableFilteredCandidates.length"
                class="cd-button cd-button-outline cd-button-sm"
                :disabled="buildingPlan || isEvaluatingCurrent"
                @click="selectAllFilteredCheckable(true)"
              >
                {{ t("全选", "Select all") }}
              </button>
            <button
              class="cd-button cd-button-primary cd-button-sm"
              :disabled="!selectedCandidatesList.length || buildingPlan || isEvaluatingCurrent"
              @click="openApprovalGate"
            >
              <span v-if="buildingPlan" class="cd-spinner cd-spinner-invert" aria-hidden="true" />
              {{
                buildingPlan
                  ? t("准备中…", "Preparing…")
                  : t("清理所选", "Clean selected")
              }}
            </button>
          </div>
        </div>
      </div>
    </div>

    <ApprovalDrawer
      :plan="approvalPlan"
      :volumes="overview?.volumes ?? []"
      :locale="locale"
      :default-track="defaultTrack"
      :default-cooling-hours="defaultCoolingHours"
      :hidden-path-count="approvalHiddenCount"
      @close="approvalPlan = null"
      @executed="onPlanExecuted"
      @open-recovery="openRecovery"
    />

    <RightDrawer
      :open="vhdxDialogOpen"
      :title="t('虚拟磁盘压缩 (.vhdx)', 'Virtual Disk Compaction (.vhdx)')"
      :subtitle="t('只读回收虚拟磁盘空闲块，不改动内部文件。', 'Reclaims unused virtual disk blocks read-only without modifying files.')"
      :locale="locale"
      :closable="!vhdxBusy"
      @close="closeVhdxDialog"
    >
      <VhdxCompactPanel
        v-if="vhdxDialogOpen"
        :locale="locale"
        compact
        :refresh-after-run="refreshOverviewOnly"
      />
      <template #footer>
        <button type="button" class="cd-button cd-button-quiet" :disabled="vhdxBusy" @click="closeVhdxDialog">
          {{ t("关闭", "Close") }}
        </button>
      </template>
    </RightDrawer>

    <AiAnalysisDrawer
      :open="aiDrawerOpen && !settingsOpen && workspace !== 'recovery'"
      :locale="locale"
      :context="activeAiContext"
      :cache-key="activeAiCacheKey"
      :endpoint="aiEndpoint"
      v-model:model="aiModel"
      :api-key="aiKey"
      @close="aiDrawerOpen = false"
      @configure="openAiSettingsFromDrawer"
      @locate="locatePathFromAi"
    />

    <ToastHost :locale="locale" />
    <PathContextMenu :locale="locale" />
    <ConfirmDialogHost :locale="locale" />
  </div>
</template>
