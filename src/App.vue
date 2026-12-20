<script setup lang="ts">
import { computed, defineAsyncComponent, nextTick, onMounted, onUnmounted, ref, watch } from "vue";
import { previewState } from "./localPreview";
const LocalPreview = defineAsyncComponent(() => import("./components/LocalPreview.vue"));
const analysisView = ref<"dirs" | "large" | "change">("dirs");
function showLargeFiles() {
  resetFolderScope();
  analysisView.value = "large";
  switchWorkspace("analysis");
}
import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import Icon, { type IconName } from "./components/Icon.vue";
const DiskAnalysis = defineAsyncComponent(() => import("./components/DiskAnalysis.vue"));
const ApprovalDrawer = defineAsyncComponent(() => import("./components/ApprovalDrawer.vue"));
const DuplicatesPanel = defineAsyncComponent(() => import("./components/DuplicatesPanel.vue"));
const SystemPanel = defineAsyncComponent(() => import("./components/SystemPanel.vue"));
const RelocatePanel = defineAsyncComponent(() => import("./components/RelocatePanel.vue"));
const VaultRecyclePanel = defineAsyncComponent(() => import("./components/VaultRecyclePanel.vue"));
const OrphansImPanel = defineAsyncComponent(() => import("./components/OrphansImPanel.vue"));
const VhdxCompactPanel = defineAsyncComponent(() => import("./components/VhdxCompactPanel.vue"));
const AiCleanupReview = defineAsyncComponent(() => import("./components/AiCleanupReview.vue"));
import AiAnalysisDrawer from "./components/AiAnalysisDrawer.vue";
import type { AuditKind } from "./components/SpecialCleanupDialog.vue";
import type { SpecialToolKind } from "./components/SpecialCleanupPanel.vue";
const SpecialCleanupDialog = defineAsyncComponent(() => import("./components/SpecialCleanupDialog.vue"));
const SpecialCleanupPanel = defineAsyncComponent(() => import("./components/SpecialCleanupPanel.vue"));
import AppSelect, { type AppSelectGroup } from "./components/AppSelect.vue";
import WindowControls from "./components/WindowControls.vue";
import PathContextMenu from "./components/PathContextMenu.vue";
import ToastHost from "./components/ToastHost.vue";
import ConfirmDialogHost from "./components/ConfirmDialogHost.vue";
import { confirmState, openPathMenu, pushToast, requestConfirm, revealInExplorer } from "./uiFeedback";
import {
  aiAppsState,
  aiDeviceState,
  aiAndroidStorageState,
  aiDuplicatesByDrive,
  aiMigrationState,
  aiProcessesState,
  aiResultCache,
  aiSpecialistsState,
  aiStartupState,
  aiSystemSubTab,
  androidLocateHandler,
  fileExtensionLabel,
  toMiB,
  toSignedMiB,
  type AiContextItem,
  type AiContextMetric,
  type AiLocalItemMeta,
  type AiPageContext,
} from "./aiContext";
import { containsPath, formatCandidateDisplayName, observedCleanupFolders, normalizePath, summarizeStorageCategories } from "./scanInsights";
import {
  assessCandidatesWithAi,
  candidateToImpactInput,
  impactVerdictMeta,
  summarizeImpactToast,
  type CandidateImpactResult,
} from "./aiImpact";
import { cleanupExclusions, cleanupPathBytes, cleanupPathKey, estimatedSelection, isCleanupAction, mergeRefreshedCleanupRules, overlapsCleanupPath, selectCleanupPaths } from "./cleanupSelection";
import type { SettingsTab } from "./components/SettingsWorkspace.vue";
const SettingsWorkspace = defineAsyncComponent(() => import("./components/SettingsWorkspace.vue"));
import { CATEGORY_LABELS, driveSpaceLevel, formatBytes, formatSignedBytes, TIER_META } from "./format";
import type {
  AppMetadata,
  CandidateMatch,
  CleanPlan,
  CleanupEvalProgress,
  DirNode,
  DownloadedUpdate,
  ObservedFolderStat,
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

const AndroidStoragePanel = defineAsyncComponent(() => import("./components/AndroidStoragePanel.vue"));
const AndroidBackups = defineAsyncComponent(() => import("./components/AndroidBackups.vue"));
const AppUninstallPanel = defineAsyncComponent(() => import("./components/AppUninstallPanel.vue"));

type Workspace = "analysis" | "cleanup" | "android" | "recovery" | "system";
type CleanupView = "cleaner" | "apps" | "specialists" | "duplicates" | "relocate";
type CleanupGroup = "recommended" | "review" | "special";
type CleanerPreset = "all" | CleanupGroup | `tier:${RiskTier}` | `cat:${RuleCategory}`;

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
const usedPercent = computed(() => currentVolume.value
  ? Math.min(100, Math.max(0, 100 - currentVolume.value.free_percent)) : 0);
const spaceLow = computed(() => currentVolume.value && ["critical", "high"].includes(driveSpaceLevel(currentVolume.value)));
const resolvedTheme = computed<ResolvedTheme>(() =>
  themeMode.value === "system"
    ? systemPrefersDark.value
      ? "dark"
      : "light"
    : themeMode.value
);

const scanSpeed = ref<ScanSpeed>(readPref("cleandisk.speed", "balanced"));
const savedTrack = readPref<VaultMode>("cleandisk.track", "recycle_bin");
const defaultTrack = ref<VaultMode>(
  savedTrack === "same_volume" || savedTrack === "cross_volume" ? savedTrack : "recycle_bin"
);
if (savedTrack !== defaultTrack.value) {
  try { localStorage.removeItem("cleandisk.track"); } catch { /* Storage disabled. */ }
}
const defaultCoolingHours = ref<number>(Number(readPref("cleandisk.cooling", "72")) || 72);
const autoCheckUpdates = ref<boolean>(readPref<string>("cleandisk.update.autoCheck", "true") !== "false");
const minimizeToTray = ref<boolean>(
  readPref<string>("cleandisk.window.minimizeToTray", "true") !== "false"
);

const appMeta = ref<AppMetadata>({
  name: "CleanDisk",
  version: "0.1.6",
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
let unlistenUpdateProgress: UnlistenFn | null = null;
const UPDATE_CHECK_INTERVAL_MS = 12 * 60 * 60 * 1000;

const sidebarCollapsed = ref(false);
const settingsOpen = ref(false);
const aiDrawerOpen = ref(false);
const settingsTab = ref<SettingsTab>("general");
const workspace = ref<Workspace>("cleanup");
const recoverySection = ref<"vault" | "recycle" | "android">("vault");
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
  elevated?: boolean;
  planResp: PlanEvaluationResponse;
  selectedPathKeys: Set<string>;
  skippedPaths: string[];
  expandedRuleIds: Set<string>;
  preset: CleanerPreset;
  quickOnly?: boolean;
  evaluatedAt: number;
  snapshotId: string | null;
}

function driveKey(root: string): string {
  const norm = normalizePath(root);
  return norm.length >= 2 && norm[1] === ":" ? norm.slice(0, 2) : norm;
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
const cleanupRequestByDrive: Record<string, number> = {};
let cleanupRequestSequence = 0;
const evalStartedAtByDrive = ref<Record<string, number>>({});
const contextualStartedAtByDrive = ref<Record<string, number>>({});
const dupScanningDrives = ref<Record<string, boolean>>({});
const dupScopeByDrive = ref<Record<string, string>>({});
const visitedDupDrives = ref<string[]>([]);
const analysisVisited = ref(false);
const androidVisited = ref(false);
watch(() => workspace.value === "analysis", (on) => {
  if (on) analysisVisited.value = true;
}, { immediate: true });
watch(() => workspace.value === "android" && !settingsOpen.value, (on) => {
  if (on) androidVisited.value = true;
}, { immediate: true });
const buildingPlan = ref(false);
const approvalPlan = ref<CleanPlan | null>(null);
const approvalDrive = ref("");
const approvalSource = ref<"cleaner" | "im" | "large_files" | "observed">("cleaner");
const specialToolStatus = ref<Record<string, string>>({});
const imRefreshSeq = ref(0);

const scanning = ref(false);
const elevatingScan = ref(false);
const elevatingTarget = ref("");
const cancellingScan = ref(false);
const scanningDrive = ref("");
const scanProgress = ref<ScanProgress | null>(null);
const scanTarget = ref("");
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
const savingRetention = ref(false);
const disabledCleanupRules = ref<string[]>([]);
const retentionError = ref("");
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
let aiKeyLoaded = false;
let aiKeySaveTimer: number | null = null;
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
watch(aiKey, (value) => {
  if (!aiKeyLoaded) return;
  if (aiKeySaveTimer !== null) window.clearTimeout(aiKeySaveTimer);
  aiKeySaveTimer = window.setTimeout(() => {
    aiKeySaveTimer = null;
    void invoke("save_ai_api_key", { apiKey: value.trim() }).catch(() => {});
  }, 300);
});
const relocationSource = ref("");

let unlistenProgress: UnlistenFn | null = null;
let unlistenEvalProgress: UnlistenFn | null = null;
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
    if (downloadedUpdate.value && res.download_name && downloadedUpdate.value.file_name !== res.download_name) {
      downloadedUpdate.value = null;
      updateDownloadPercent.value = null;
    }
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
    } else if (!silent && res.status === "up_to_date") {
      pushToast(t("已是最新版本", "You are up to date"), "info");
    } else if (!silent && res.status === "no_releases") {
      pushToast(t("暂无正式版本", "No stable releases yet"), "info");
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
    } catch (err) {
      pushToast(String(err), "error");
    }
    return;
  }
  let release = updateInfo.value;
  if (!release || !release.download_url) {
    await checkForUpdates(false);
    release = updateInfo.value;
  }
  if (!release || release.status !== "update_available") return;
  if (!release.download_url) {
    try {
      await invoke("open_external_url", { url: release.release_url });
    } catch (err) {
      pushToast(String(err), "error");
    }
    return;
  }
  downloadingUpdate.value = true;
  updateDownloadPercent.value = 0;
  updateError.value = "";
  try {
    const saved = await invoke<DownloadedUpdate>("download_update_installer", {
      url: release.download_url,
      fileName: release.download_name,
      expectedSize: release.download_size,
      checksumUrl: release.checksum_url ?? null,
    });
    downloadedUpdate.value = saved;
    updateDownloadPercent.value = 100;
    pushToast(
      saved.sha256_verified
        ? t(`已下载并校验 ${saved.file_name}，正在启动安装程序…`, `Downloaded & verified ${saved.file_name}; launching…`)
        : t(`已下载 ${saved.file_name}，正在启动安装程序…`, `Downloaded ${saved.file_name}; launching…`),
      "ok",
      5000
    );
    await invoke("launch_downloaded_update", { filePath: saved.file_path });
  } catch (err) {
    updateDownloadPercent.value = null;
    const msg = String(err);
    updateError.value = msg;
    pushToast(msg, "error", 6000);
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
  { id: "cleanup", icon: "broom", zh: "清理空间", en: "Cleanup" },
  { id: "analysis", icon: "chart-bar", zh: "空间分析", en: "Disk analysis" },
  { id: "recovery", icon: "archive-restore", zh: "恢复中心", en: "Recovery" },
  { id: "android", icon: "phone", zh: "手机存储", en: "Phone storage" },
  { id: "system", icon: "monitor", zh: "系统信息", en: "System" },
];
const cleanupViews: Array<{ id: CleanupView; zh: string; en: string }> = [
  { id: "cleaner", zh: "智能清理", en: "Smart clean" },
  { id: "apps", zh: "应用卸载", en: "Uninstall" },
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
  const enabled = (candidate: CandidateMatch) => !disabledCleanupRules.value.includes(candidate.rule_id.toLowerCase());
  const base = (planResp.value?.summary.candidates ?? []).filter(enabled);
  const extra = contextualCandidates.value.filter(enabled);
  if (!extra.length) return base;
  const byId = new Map<string, CandidateMatch>();
  for (const c of base) byId.set(c.rule_id, c);
  for (const c of extra) byId.set(c.rule_id, c);
  return Array.from(byId.values()).sort((a, b) => b.eligible_bytes - a.eligible_bytes);
});

const rawObservedFolders = computed(() =>
  currentPlanEntry.value?.quickOnly
    ? []
    : observedCleanupFolders(
        driveSnapshot.value,
        allCandidates.value,
        currentVolume.value?.is_system_drive
      )
);
const observedLiveStats = ref<Record<string, ObservedFolderStat>>({});
const observedRefreshSeq = ref(0);
let observedVerifyRevision = 0;

watch(
  [() => rawObservedFolders.value.map((f) => f.node.path).join("\0"), observedRefreshSeq],
  async () => {
    const paths = rawObservedFolders.value.map((f) => f.node.path);
    const rev = ++observedVerifyRevision;
    if (!paths.length) return;
    try {
      const stats = await invoke<ObservedFolderStat[]>("verify_observed_folders", { paths });
      if (rev !== observedVerifyRevision) return;
      const next = { ...observedLiveStats.value };
      for (const s of stats) {
        next[normalizePath(s.path)] = s;
      }
      observedLiveStats.value = next;
    } catch {
      // Keep snapshot-derived fallback on non-fatal verification errors.
    }
  },
  { immediate: true }
);

const observedFolders = computed(() => {
  const MIN_OBSERVED_BYTES = 10 * 1024 * 1024;
  const out = [];
  for (const item of rawObservedFolders.value) {
    const live = observedLiveStats.value[normalizePath(item.node.path)];
    if (live) {
      if (!live.exists || live.ondisk_bytes < MIN_OBSERVED_BYTES) continue;
      out.push({
        ...item,
        node: {
          ...item.node,
          ondisk_bytes: live.ondisk_bytes,
          file_count: live.file_count,
        },
      });
    } else {
      out.push(item);
    }
  }
  return out.sort((a, b) => b.node.ondisk_bytes - a.node.ondisk_bytes);
});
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

const cleanupGroups = [
  { id: "recommended", tier: "L4", zh: "建议处理", en: "Recommended" },
  { id: "review", tier: "L3", zh: "需你确认", en: "Review first" },
  { id: "special", tier: "L2", zh: "专项 / 只读", en: "Guided / Audit" },
] as const;

function cleanupGroup(candidate: CandidateMatch): CleanupGroup {
  if (!isCleanupAction(candidate)) return "special";
  return candidate.recommended ? "recommended" : "review";
}

const cleanupGroupTotals = computed(() => {
  const totals = {
    recommended: { count: 0, bytes: 0 },
    review: { count: 0, bytes: 0 },
    special: { count: 0, bytes: 0 },
  };
  for (const candidate of allCandidates.value) {
    const group = cleanupGroup(candidate);
    const item = group === "special" ? candidate : selectCleanupPaths(candidate, canSelectPath);
    if (!item) continue;
    totals[group].count++;
    totals[group].bytes += item.eligible_bytes;
  }
  return totals;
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
        ...cleanupGroups.map((group) => ({
          value: group.id,
          label: t(group.zh, group.en),
          dotRisk: group.tier,
        })),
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

function toggleStatFilter(target: CleanerPreset) {
  cleanerPreset.value = cleanerPreset.value === target ? "all" : target;
}

watch(
  [allCandidates, cleanerPreset],
  () => {
    const current = cleanerPreset.value;
    if (current === "all" || cleanupGroups.some((group) => group.id === current) || !allCandidates.value.length) return;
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
    if (cleanupGroups.some((group) => group.id === preset) && cleanupGroup(candidate) !== preset) return false;
    if (preset.startsWith("tier:") && candidate.tier !== preset.slice(5)) return false;
    if (preset.startsWith("cat:") && candidate.category !== preset.slice(4)) return false;
    return (
      !term ||
      [
        candidate.name_zh,
        candidate.name_en,
        formatCandidateDisplayName(candidate, locale.value),
        ...candidate.matched_paths,
      ].some((value) =>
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
  estimatedSelection(selectedCandidatesList.value.flatMap(c =>
    c.matched_paths.map((path, i) => ({ path, estimated_bytes: cleanupPathBytes(c, i) }))))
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
        skipped.set(normalizePath(path), path);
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

async function clearAnalysisHistory() {
  if (scanning.value || elevatingScan.value || !(await requestConfirm({
    title: t("清除分析历史", "Clear analysis history"),
    message: t("清除所有盘的扫描快照和增长对比。保留隔离文件、还原记录、保护设置和目录联接保护信息。",
      "Clear snapshots and comparisons on all drives. Keep vault files, recovery records, exclusions and junction protection."),
    confirmText: t("清除历史", "Clear history"), cancelText: t("取消", "Cancel"), tone: "danger",
  }))) return;
  try {
    await invoke("clear_analysis_history");
    for (const key of Object.keys(driveLoadSeq)) driveLoadSeq[key]++;
    snapshotCache.value = {};
    loadingSnapshots.value = {};
    resetFolderScope();
    analysisView.value = "dirs";
    pushToast(t("分析历史已清除", "Analysis history cleared"), "ok");
  } catch (err) { pushToast(String(err), "error"); }
}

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
      labelZh: "清理与压缩",
      labelEn: "Clean & compact",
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
const cleanupSections = computed(() => {
  const cleanable = cleanupRows.value.filter((row) => isCleanupAction(row.candidate));
  const special = cleanupRows.value.filter((row) => !isCleanupAction(row.candidate));
  const sections: Array<{
    id: "cleanable" | "special";
    titleZh: string;
    titleEn: string;
    rows: typeof cleanupRows.value;
    bytes: number;
  }> = [];
  if (cleanable.length) {
    sections.push({
      id: "cleanable",
      titleZh: "可清理项",
      titleEn: "Cleanable items",
      rows: cleanable,
      bytes: cleanable.reduce((sum, row) => sum + row.candidate.eligible_bytes, 0),
    });
  }
  if (special.length) {
    sections.push({
      id: "special",
      titleZh: "专项处理与目录迁移",
      titleEn: "Guided tools & migration",
      rows: special,
      bytes: special.reduce((sum, row) => sum + row.candidate.eligible_bytes, 0),
    });
  }
  return sections;
});

const aiDrawerRef = ref<InstanceType<typeof AiAnalysisDrawer> | null>(null);
const impactByRuleKey = ref<Record<string, CandidateImpactResult>>({});
const impactBusyKeys = ref<Set<string>>(new Set());
const impactBatchBusy = ref(false);
const impactError = ref("");
const impactProgress = ref({ done: 0, total: 0, batchIndex: 0, batchCount: 0 });
const impactElapsedMs = ref(0);
let impactClockTimer: number | null = null;
let impactStartedAt = 0;
let impactAbortCtrl: AbortController | null = null;

function startImpactClock() {
  stopImpactClock();
  impactStartedAt = Date.now();
  impactElapsedMs.value = 0;
  impactClockTimer = window.setInterval(() => {
    impactElapsedMs.value = Date.now() - impactStartedAt;
  }, 200);
}

function stopImpactClock() {
  if (impactClockTimer !== null) {
    window.clearInterval(impactClockTimer);
    impactClockTimer = null;
  }
}

function cancelImpactAssessment() {
  impactAbortCtrl?.abort();
}

const impactPhaseLabel = computed(() => {
  const { done, total } = impactProgress.value;
  if (done === 0 && impactElapsedMs.value < 1800) {
    return t(`采集目录特征 (${total} 项)`, `Sampling metadata (${total})`);
  }
  return t(`风险评估 ${done}/${total}`, `Risk check ${done}/${total}`);
});

const impactProgressPct = computed(() => {
  const { done, total } = impactProgress.value;
  if (!total || done <= 0) return 0;
  return Math.min(98, Math.max(12, Math.round((done / total) * 100)));
});

const riskyFilteredCandidates = computed(() =>
  filteredCandidates.value
    .filter((c) => c.tier !== "L4")
    .slice()
    .sort((a, b) => b.eligible_bytes - a.eligible_bytes)
);

const unassessedRiskyCandidates = computed(() =>
  riskyFilteredCandidates.value.filter((c) => !getImpactFor(c))
);

function impactKeyFor(candidate: CandidateMatch): string {
  return `${currentDriveKey.value}:${candidate.rule_id}`;
}

function getImpactFor(candidate: CandidateMatch): CandidateImpactResult | null {
  return impactByRuleKey.value[impactKeyFor(candidate)] ?? null;
}

function isImpactBusy(candidate: CandidateMatch): boolean {
  return impactBusyKeys.value.has(impactKeyFor(candidate));
}

async function assessCandidatesImpact(targets: CandidateMatch[], isBatch = false) {
  if (!targets.length) return;
  if (!aiKey.value.trim() || !aiEndpoint.value.trim() || !aiModel.value.trim()) {
    openAiSettingsFromDrawer();
    return;
  }
  // In batch mode, prioritize unassessed risky items first; when all are done, re-assess all.
  const baseTargets = isBatch
    ? targets.some((c) => !getImpactFor(c))
      ? targets.filter((c) => !getImpactFor(c))
      : targets
    : targets;
  const ordered = baseTargets
    .slice()
    .sort((a, b) => b.eligible_bytes - a.eligible_bytes);
  const driveKey = currentDriveKey.value;
  const keys = ordered.map((c) => `${driveKey}:${c.rule_id}`);
  const nextBusy = new Set(impactBusyKeys.value);
  for (const k of keys) nextBusy.add(k);
  impactBusyKeys.value = nextBusy;
  let ctrl: AbortController | null = null;
  if (isBatch) {
    impactAbortCtrl?.abort();
    ctrl = new AbortController();
    impactAbortCtrl = ctrl;
    impactBatchBusy.value = true;
    impactProgress.value = {
      done: 0,
      total: ordered.length,
      batchIndex: 1,
      batchCount: Math.ceil(ordered.length / 4),
    };
    startImpactClock();
  }
  impactError.value = "";
  try {
    const inputs = ordered.map((c) => ({
      ...candidateToImpactInput(c, formatCandidateDisplayName(c, locale.value), locale.value),
      key: `${driveKey}:${c.rule_id}`,
    }));
    const results = await assessCandidatesWithAi(inputs, {
      endpoint: aiEndpoint.value,
      model: aiModel.value,
      apiKey: aiKey.value,
      locale: locale.value,
      signal: ctrl?.signal,
      onProgress: (prog) => {
        if (isBatch) {
          impactProgress.value = {
            done: prog.completed,
            total: prog.total,
            batchIndex: prog.batchIndex,
            batchCount: prog.batchCount,
          };
        }
        if (prog.partialResults && Object.keys(prog.partialResults).length) {
          impactByRuleKey.value = { ...impactByRuleKey.value, ...prog.partialResults };
        }
        if (prog.completedKeys?.length) {
          const remaining = new Set(impactBusyKeys.value);
          for (const doneKey of prog.completedKeys) remaining.delete(doneKey);
          impactBusyKeys.value = remaining;
        }
      },
    });
    impactByRuleKey.value = { ...impactByRuleKey.value, ...results };
    const assessedCount = Object.keys(results).length;
    const aborted = Boolean(ctrl?.signal.aborted);
    pushToast(
      summarizeImpactToast(results, locale.value, {
        single: !isBatch && ordered.length === 1,
        aborted,
      }),
      aborted ? "info" : assessedCount > 0 ? "ok" : "info",
      4200
    );
  } catch (e) {
    const msg = String(e);
    impactError.value = msg;
    pushToast(msg, "error", 5000);
  } finally {
    const cleared = new Set(impactBusyKeys.value);
    for (const k of keys) cleared.delete(k);
    impactBusyKeys.value = cleared;
    if (isBatch) {
      if (impactAbortCtrl === ctrl) impactAbortCtrl = null;
      impactBatchBusy.value = false;
      stopImpactClock();
    }
  }
}

async function askAiAboutCandidate(candidate: CandidateMatch) {
  if (!aiKey.value.trim() || !aiEndpoint.value.trim() || !aiModel.value.trim()) {
    openAiSettingsFromDrawer();
    return;
  }
  const name = formatCandidateDisplayName(candidate, locale.value);
  const prompt =
    locale.value === "zh"
      ? `评估「${name}」（${formatBytes(candidate.eligible_bytes)}，${candidate.tier}）：简明说明清理影响、恢复成本及建议操作。`
      : `Assess "${name}" (${formatBytes(candidate.eligible_bytes)}, ${candidate.tier}): concise impact, recovery cost, and recommended action.`;
  aiDrawerOpen.value = true;
  await nextTick();
  aiDrawerRef.value?.askPrompt(prompt);
}

watch(selectedDrive, () => {
  impactError.value = "";
});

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

  const makeScope = (
    scope: AiPageContext["scope"],
    title: [string, string],
    hint: [string, string],
    empty: [string, string],
    quickPromptsZh: string[],
    quickPromptsEn: string[],
    st: { fingerprint: string; summaryMetrics: AiContextMetric[]; items: AiContextItem[]; localMeta: Record<number, AiLocalItemMeta> } | null
  ): AiPageContext => ({
    scope,
    scopeTitleZh: title[0],
    scopeTitleEn: title[1],
    scopeHintZh: hint[0],
    scopeHintEn: hint[1],
    emptyHintZh: empty[0],
    emptyHintEn: empty[1],
    quickPromptsZh,
    quickPromptsEn,
    fingerprint: st?.fingerprint ?? "empty",
    summaryMetrics: st?.summaryMetrics ?? [],
    items: st?.items ?? [],
    localMeta: st?.localMeta ?? {},
  });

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
            : defaultTrack.value === "permanent_delete"
              ? t("永久性删除", "Permanent delete")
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
        if (selectedBytesTotal.value > 0) {
          summaryMetrics.push({
            key: t("当前已选", "Selected"),
            value: `${formatBytes(selectedBytesTotal.value)} (${selectedPathCount.value})`,
          });
        }
      }
      const cleanableCands = cands.filter((c) => isCleanupAction(c));
      const specialCands = cands.filter((c) => !isCleanupAction(c));
      const prioritizedCands = [
        ...cleanableCands.filter((c) => c.tier !== "L4").slice(0, 8),
        ...cleanableCands.filter((c) => c.tier === "L4").slice(0, 4),
        ...specialCands.slice(0, 6),
      ];
      for (const c of prioritizedCands) {
        const itemId = id++;
        const name = formatCandidateDisplayName(c, loc);
        const desc = loc === "zh" ? c.description_zh : c.description_en;
        const closeHint = c.required_closed_processes?.length
          ? `close: ${c.required_closed_processes.join(", ")}`
          : "";
        const kindTag = isCleanupAction(c) ? "cleanable" : "special_action";
        items.push({
          id: itemId,
          label: name,
          category: c.category,
          size_mib: toMiB(c.eligible_bytes),
          count: c.eligible_files,
          age_days: c.min_age_days ?? undefined,
          risk_tag: `${c.tier}_${kindTag}${c.opt_in_only ? "_opt_in" : ""}${c.need_admin ? "_admin" : ""}`,
          detail: [c.action, `rebuild:${c.rebuild_cost}`, `${c.matched_paths.length} dirs`, closeHint, desc]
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
      obs.slice(0, 4).forEach(({ node, signal }, idx) => {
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

      return makeScope(
        "smart_cleanup",
        ["智能清理", "Smart cleanup"],
        ["排序清理优先级、提示需关闭进程并评估规则外目录", "Prioritize cleanup items, lock notes & unruled cache clues"],
        ["请先运行当前磁盘的清理分析。", "Run cleanup analysis on this drive first."],
        [
          "逐项评估当前中高风险项清理后的具体影响",
          "哪些最安全且释放空间最多？",
          "清理前需要先关闭哪些软件？",
          "哪些缓存清理后重建/重下成本较高？",
          "当前清理方式与回收站策略怎么选？",
          "需要管理员权限的项目是否值得清？",
        ],
        [
          "Explain exact impact of each medium/high-risk item",
          "Safest high-impact items?",
          "Which apps to close first?",
          "Which caches are costly to rebuild/redownload?",
          "Recycle Bin vs vault strategy?",
          "Are admin-required items worth it?",
        ],
        {
          fingerprint: `${currentDriveKey.value}:${defaultTrack.value}:${cands.length}:${resp?.summary.total_reclaimable_l4_bytes ?? 0}:${resp?.summary.total_reclaimable_l3_bytes ?? 0}:${obs.length}:${loc}`,
          summaryMetrics,
          items,
          localMeta,
        }
      );
    }

    if (cleanupView.value === "apps") {
      return makeScope(
        "app_uninstall",
        ["应用卸载", "Uninstall"],
        ["识别可清理失效项、体积大或陈旧应用，规避系统运行库误删", "Spot stale entries, large/old apps & protect shared runtimes"],
        ["正在读取已安装应用列表…", "Loading installed applications…"],
        [
          "哪些占用大且较久未更新的应用可优先评估卸载？",
          "有哪些失效项或多余版本可以安全清理？",
          "哪些运行库或驱动绝对不要误删？",
        ],
        [
          "Which large or old apps should I review first?",
          "Any stale entries or duplicate versions to clean?",
          "Which runtimes or drivers must stay installed?",
        ],
        aiAppsState.value
      );
    }

    if (cleanupView.value === "specialists") {
      return makeScope(
        "specialists",
        ["专项清理", "Deep clean"],
        ["评估通讯存储与待复核软件残留目录", "Assess messaging storage & residual folders"],
        ["请先运行「扫描存储」或「软件残留清理」。", "Run storage scan or residual scan first."],
        [
          "待复核软件残留怎么判断能否删？",
          "通讯附件与缓存如何安全减负？",
          "哪些项目优先清理收益最高？",
          "虚拟磁盘压缩前要注意什么？",
          "如何避免误删仍在使用的应用数据？",
        ],
        [
          "How to verify review residuals?",
          "Safe way to trim messaging files?",
          "Highest-impact items to clean first?",
          "Checks before compacting VHDX?",
          "How to avoid removing active app data?",
        ],
        aiSpecialistsState.value
      );
    }

    if (cleanupView.value === "duplicates") {
      return makeScope(
        "duplicates",
        ["重复文件", "Duplicates"],
        ["基于扩展名与同盘属性给出保留与硬链接策略", "Keep policy & hardlink advice from file extensions only"],
        ["请先点击「开始扫描」或快捷预设。", "Run a duplicate scan first."],
        [
          "硬链接合并还是移入隔离区？",
          "哪些文件类型的重复收益最高？",
          "硬链接合并有什么限制和风险？",
          "多份重复文件按什么原则保留？",
          "跨盘重复文件怎么处理更稳妥？",
        ],
        [
          "Hardlink merge vs vault?",
          "Highest-impact duplicate types?",
          "Hardlink caveats and limits?",
          "Which copy should I keep?",
          "How to handle cross-drive duplicates?",
        ],
        aiDuplicatesByDrive.value[currentDriveKey.value] ?? null
      );
    }

    return makeScope(
      "migration",
      ["目录迁移", "Migration"],
      ["评估目录联接迁移兼容性与切换前注意事项", "Evaluate NTFS junction compatibility & switch precautions"],
      ["请先扫描磁盘获取候选大目录，或创建迁移任务。", "Scan the drive for candidates or create a migration task first."],
      [
        "哪类大目录最适合迁移到其他盘？",
        "切换目录联接前需要检查什么？",
        "迁移后何时可以删除原盘备份？",
        "哪些目录不建议用联接迁移？",
        "目标盘空间是否充足、如何回滚？",
      ],
      [
        "Best large folders to migrate?",
        "Checks before switching junction?",
        "When is it safe to remove backup?",
        "Which folders should not be migrated?",
        "Is target space sufficient & rollback?",
      ],
      aiMigrationState.value
    );
  }

  if (workspace.value === "android") {
    return makeScope(
      "android_storage",
      ["手机存储", "Phone storage"],
      ["按目录占比、龄期、大文件、重复副本与照片筛选制定清理方案", "Cleanup recommendations by folder usage, age, duplicates & photo review"],
      ["请先在「手机存储」中扫描已连接的移动设备。", "Scan a connected mobile device in Phone storage first."],
      [
        "手机空间主要被哪些目录和文件类型占用？",
        "为什么已扫描体积远小于手机已用空间？",
        "对比上次扫描，新增空间主要来自哪里？",
        "哪些大视频或陈旧大文件最适合导出至本地释放空间？",
        "哪些重复副本、相似照片或低质照片清理收益最高？",
        "应用媒体、截屏、安装包和音频分别建议如何处理？",
        "哪些是只读受保护项？清理前如何评估云同步影响？",
        "按安全级别与释放收益排序，制定分步清理方案",
      ],
      [
        "Which folders and file types use the most space?",
        "Why is scanned size much smaller than used space?",
        "Where did storage growth come from since last scan?",
        "Which large videos or aged files should be exported to PC?",
        "Which duplicates, similar or low-quality photos save most space?",
        "How should app media, screenshots, installers & audio be handled?",
        "What is read-only, and how does cleanup affect cloud sync?",
        "Build a step-by-step cleanup plan ranked by safety & impact",
      ],
      aiAndroidStorageState.value
    );
  }

  // System workspace
  if (aiSystemSubTab.value === "startup") {
    return makeScope(
      "startup",
      ["启动项", "Startup"],
      ["识别常见自启动项用途并评估停用影响", "Identify startup entries & impact of disabling"],
      ["正在读取启动项列表，请稍候。", "Waiting for startup entries to load."],
      [
        "哪些自启动项通常可以安全停用？",
        "哪些涉及驱动或安全不要关闭？",
        "开机变慢最可能受哪些项影响？",
        "停用后如需恢复该怎么操作？",
      ],
      [
        "Which entries are safe to disable?",
        "Which driver/security items to keep?",
        "Biggest impact on boot time?",
        "How to restore if something breaks?",
      ],
      aiStartupState.value
    );
  }

  if (aiSystemSubTab.value === "device") {
    return makeScope(
      "device",
      ["设备配置", "Device"],
      ["总结硬件配置均衡性与内存/存储/温度状态", "Summarize hardware balance, RAM, storage & thermals"],
      ["正在读取硬件信息，请稍候。", "Waiting for hardware info to load."],
      [
        "整体硬件配置是否均衡？",
        "内存和硬盘目前有无瓶颈？",
        "磁盘温度与健康状态需要关注吗？",
        "如果考虑升级，优先升哪一项？",
      ],
      [
        "Is the overall hardware balanced?",
        "Any RAM or storage bottlenecks?",
        "Disk temperature or health concerns?",
        "Best upgrade priority if needed?",
      ],
      aiDeviceState.value
    );
  }

  return makeScope(
    "processes",
    ["运行进程", "Processes"],
    ["解释当前高占用进程角色并提示核查步骤", "Explain top resource processes & safe check steps"],
    ["正在采集进程快照，请稍候。", "Waiting for process list to load."],
    [
      "当前高占用进程分别是什么？",
      "有没有异常或可安全关闭的进程？",
      "哪些系统关键进程不要结束？",
      "如何排查持续高 CPU 或内存占用？",
    ],
    [
      "What are the top resource processes?",
      "Anything unusual or safe to close?",
      "Which system processes must stay?",
      "How to investigate sustained load?",
    ],
    aiProcessesState.value
  );
});

const activeAiCacheKey = computed(() =>
  workspace.value === "system" || workspace.value === "android"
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
  if (clean.startsWith("android:")) {
    const key = clean.slice("android:".length);
    if (key) androidLocateHandler.value?.(key);
    return;
  }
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
  if (view === "cleanup" && cleanupView.value === "duplicates") {
    registerVisitedDupDrive(selectedDrive.value);
  }
}

function openRecovery(result: PlanExecutionResult) {
  if (result.track_mode === "permanent_delete") return;
  recoverySection.value = result.track_mode === "recycle_bin" ? "recycle" : "vault";
  recoverySession.value = recoverySection.value === "vault" ? result.session_id : "";
  approvalPlan.value = null;
  if (approvalDrive.value) selectedDrive.value = approvalDrive.value;
  switchWorkspace("recovery");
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
  analysisView.value = "dirs";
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

let activeScanSeq = 0;

async function runReadOnlyScan(customPath?: string) {
  if (scanning.value || elevatingScan.value) return;
  const seq = ++activeScanSeq;
  const root = selectedDrive.value;
  const target = customPath?.trim() || root;
  const fullDrive = normalizePath(target) === normalizePath(root);
  scanning.value = true;
  cancellingScan.value = false;
  scanningDrive.value = root;
  scanTarget.value = target;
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
    if (seq !== activeScanSeq) return;
    acceptScan(res, root, fullDrive);
    await refreshOverviewOnly();
  } catch (e) {
    if (seq !== activeScanSeq) return;
    const msg = String(e);
    if (/cancel/i.test(msg)) {
      pushToast(t("已取消扫描", "Scan cancelled"), "info");
    } else {
      pushToast(msg, "error");
    }
  } finally {
    if (seq === activeScanSeq) {
      scanning.value = false;
      cancellingScan.value = false;
      scanningDrive.value = "";
      scanTarget.value = "";
      scanStartedAt.value = 0;
      syncBgClock();
    }
  }
}

async function cancelActiveScan() {
  if (!scanning.value || cancellingScan.value) return;
  cancellingScan.value = true;
  activeScanSeq += 1;
  try {
    await invoke<boolean>("cancel_scan");
  } catch (e) {
    pushToast(String(e), "error");
  } finally {
    scanning.value = false;
    cancellingScan.value = false;
    scanningDrive.value = "";
    scanTarget.value = "";
    scanProgress.value = null;
    scanStartedAt.value = 0;
    syncBgClock();
    pushToast(t("已取消扫描", "Scan cancelled"), "info");
  }
}

async function cancelPlanEvaluation(targetRoot?: string) {
  const root = targetRoot ?? selectedDrive.value;
  const key = driveKey(root);
  if (!evaluatingDrives.value[key] || cancellingEvalByDrive.value[key]) return;
  cancellingEvalByDrive.value = { ...cancellingEvalByDrive.value, [key]: true };
  delete cleanupRequestByDrive[key];
  try {
    await invoke<boolean>("cancel_cleanup_eval", { volumeFilter: root.slice(0, 2) });
  } catch (e) {
    pushToast(String(e), "error");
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
    const nextProg = { ...evalProgressByDrive.value };
    delete nextProg[key];
    evalProgressByDrive.value = nextProg;
    syncBgClock();
    pushToast(
      t(`已取消 ${root.replace("\\", "")} 盘分析`, `Cancelled ${root.replace("\\", "")} analysis`),
      "info"
    );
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
  scanTarget.value = target;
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
    scanTarget.value = "";
    scanStartedAt.value = 0;
    syncBgClock();
  }
}

function ensurePlanForDrive(root: string) {
  const key = driveKey(root);
  if (evaluatingDrives.value[key]) return;
  const cached = planCache.value[key];
  if (!cached) return;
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
  void runPlanEvaluation(root, true, cached.quickOnly ?? true);
}

async function runPlanEvaluation(targetRoot?: string, force = true, quickOnly = true, refreshRuleIds?: Set<string>) {
  const root = targetRoot ?? selectedDrive.value;
  const key = driveKey(root);
  if (evaluatingDrives.value[key]) return;
  if (!force) {
    ensurePlanForDrive(root);
    return;
  }
  const requestId = ++cleanupRequestSequence;
  cleanupRequestByDrive[key] = requestId;
  evaluatingDrives.value = { ...evaluatingDrives.value, [key]: true };
  evalProgressByDrive.value = { ...evalProgressByDrive.value, [key]: null };
  evalStartedAtByDrive.value = { ...evalStartedAtByDrive.value, [key]: performance.now() };
  syncBgClock();
  try {
    let plan = await invoke<PlanEvaluationResponse>("evaluate_cleanup_plan", {
      volumeFilter: root.slice(0, 2),
      quickOnly,
      requestId,
      refreshRuleIds: refreshRuleIds ? [...refreshRuleIds] : null,
    });
    if (cleanupRequestByDrive[key] !== requestId) return;
    const prevEntry = planCache.value[key];
    if (prevEntry && refreshRuleIds) {
      const notes = { ...prevEntry.planResp.history_notes };
      for (const id of refreshRuleIds) delete notes[id];
      const updates = plan.history_notes;
      plan = mergeRefreshedCleanupRules(prevEntry.planResp, plan, refreshRuleIds);
      plan.history_notes = { ...notes, ...updates };
    }
    const init = new Set<string>();
    for (const c of plan.summary.candidates) {
      if (!isCleanupAction(c)) continue;
      for (const path of c.matched_paths) {
        const pathKey = cleanupPathKey(c.rule_id, path);
        if (!plan.history_notes?.[c.rule_id] && (prevEntry ? prevEntry.selectedPathKeys.has(pathKey) : c.recommended)) {
          init.add(pathKey);
        }
      }
    }
    const nextPreset: CleanerPreset = prevEntry?.preset ?? presetByDrive.value[key] ?? "all";
    presetByDrive.value = { ...presetByDrive.value, [key]: nextPreset };
    if (!refreshRuleIds) contextualCandidatesByDrive.value = { ...contextualCandidatesByDrive.value, [key]: [] };
    planCache.value = {
      ...planCache.value,
      [key]: {
        planResp: plan,
        elevated: overview.value?.is_elevated,
        selectedPathKeys: init,
        skippedPaths: prevEntry?.skippedPaths ?? [],
        expandedRuleIds: prevEntry?.expandedRuleIds ?? new Set<string>(),
        preset: nextPreset,
        evaluatedAt: refreshRuleIds && prevEntry ? prevEntry.evaluatedAt : Date.now(),
        quickOnly,
        snapshotId: snapshotCache.value[key]?.snapshot?.id ?? null,
      },
    };
  } catch (e) {
    if (cleanupRequestByDrive[key] !== requestId) return;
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
    if (cleanupRequestByDrive[key] === requestId) {
      delete cleanupRequestByDrive[key];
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

const retainedIndex = computed(() => cleanupExclusions(retainedPaths.value));
const skippedIndex = computed(() => cleanupExclusions(currentPlanEntry.value?.skippedPaths ?? []));

function isRetainedPath(path: string): boolean {
  return retainedIndex.value.overlaps(normalizePath(path));
}

function canSelectPath(path: string): boolean {
  const key = normalizePath(path);
  return !retainedIndex.value.overlaps(key) && !skippedIndex.value.overlaps(key, false);
}

function isSelectedPath(candidate: CandidateMatch, path: string): boolean {
  if (!isCleanupAction(candidate) || !selectedPathKeys.value.has(cleanupPathKey(candidate.rule_id, path))) return false;
  const key = normalizePath(path);
  return !retainedIndex.value.overlaps(key) && !skippedIndex.value.overlaps(key);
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

async function loadRetention(): Promise<boolean> {
  try {
    retainedPaths.value = await invoke<string[]>("import_retained_paths", { legacyPaths: readRetainedPaths() });
    disabledCleanupRules.value = await invoke<string[]>("list_disabled_cleanup_rules") ?? [];
    retentionError.value = "";
    return true;
  } catch (err) {
    retentionError.value = String(err);
    return false;
  }
}

async function setCleanupRuleDisabled(ruleId: string, disabled: boolean) {
  if (savingRetention.value) return;
  savingRetention.value = true;
  try {
    disabledCleanupRules.value = await invoke<string[]>("set_cleanup_rule_disabled", { ruleId, disabled });
  } catch (err) {
    pushToast(String(err), "error");
  } finally {
    savingRetention.value = false;
  }
}

async function setPathRetention(path: string, retain: boolean) {
  if (savingRetention.value) return;
  savingRetention.value = true;
  try {
    if (retentionError.value && !(await loadRetention())) throw new Error(retentionError.value);
    retainedPaths.value = await invoke<string[]>("set_retained_path", { path, retain });
  } catch (err) {
    pushToast(t("无法保存保留路径", "Could not save the retained path") + " · " + String(err), "error");
    return;
  } finally {
    savingRetention.value = false;
  }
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
    if (retentionError.value && !(await loadRetention())) throw new Error(retentionError.value);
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
        retained_paths: retainedPaths.value,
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
      .filter((d) =>
        (d.status === "recycled" || d.status === "quarantined" || d.status === "deleted") && d.moved_items > 0 && !d.skipped_items)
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
  if (!result.total_moved_items && !result.total_unverified_items && !result.total_changed_items) return;
  observedRefreshSeq.value += 1;
  if (approvalSource.value === "im") {
    imRefreshSeq.value += 1;
    return;
  }
  if (approvalSource.value === "large_files") {
    pruneLargeFilesFromCache(result, affected);
    return;
  }
  const key = driveKey(affected);
  const previous = planCache.value[key];
  const changes = result.details.filter((detail) =>
    (detail.moved_items > 0 && ["recycled", "quarantined", "deleted"].includes(detail.status))
    || (result.total_changed_items && detail.skipped_items > 0));
  const affectedCandidates = previous?.planResp.summary.candidates.filter((candidate) =>
    candidate.matched_paths.some((path) => changes.some((change) => overlapsCleanupPath(path, change.path))));
  const requiresFullScan = result.total_unverified_items || !affectedCandidates?.length
    || previous?.elevated !== overview.value?.is_elevated || !previous
    || Date.now() - previous.evaluatedAt > 10 * 60 * 1000
    || changes.some(change => !affectedCandidates.some(c => c.matched_paths.some(path => overlapsCleanupPath(path, change.path))))
    || affectedCandidates.some((candidate) => candidate.pack_id === "generic-discovery")
    || contextualCandidatesByDrive.value[key]?.some((candidate) =>
      candidate.matched_paths.some((path) => changes.some((change) => overlapsCleanupPath(path, change.path))));
  const refreshRuleIds = requiresFullScan || !affectedCandidates
    ? undefined
    : new Set(affectedCandidates.map((candidate) => candidate.rule_id));
  void runPlanEvaluation(affected, true, previous?.quickOnly ?? true, refreshRuleIds);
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
  if (approvalPlan.value || confirmState.value || document.querySelector(".cd-drawer-panel")) return;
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
    unlistenProgress = await listen<ScanProgress>("scan-progress", ({ payload }) => {
      if (!scanTarget.value || cancellingScan.value) return;
      if (payload.root_path && normalizePath(payload.root_path) !== normalizePath(scanTarget.value)) return;
      if ((scanProgress.value?.elapsed_ms ?? 0) <= payload.elapsed_ms) scanProgress.value = payload;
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
      const previous = evalProgressByDrive.value[key];
      if (key && evaluatingDrives.value[key] && !cancellingEvalByDrive.value[key]
          && payload.request_id === cleanupRequestByDrive[key]
          && payload.checked_rules >= (previous?.checked_rules ?? 0)) {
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
  try {
    const savedKey = await invoke<string>("load_saved_ai_api_key");
    if (savedKey) aiKey.value = savedKey;
  } catch {}
  aiKeyLoaded = true;
  if (!(await loadRetention())) {
    pushToast(t("无法加载保留路径，请在清理前重试", "Could not load retained paths. Retry before cleaning."), "error");
  }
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
  stopImpactClock();
  impactAbortCtrl?.abort();
  if (updateIdleTimer !== null) window.clearTimeout(updateIdleTimer);
  if (aiKeySaveTimer !== null) {
    window.clearTimeout(aiKeySaveTimer);
    aiKeySaveTimer = null;
    if (aiKeyLoaded) void invoke("save_ai_api_key", { apiKey: aiKey.value.trim() }).catch(() => {});
  }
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
      :app-meta="appMeta"
      :disabled-cleanup-rules="disabledCleanupRules"
      :saving-cleanup-policy="savingRetention"
      @restore-cleanup-rule="setCleanupRuleDisabled($event, false)"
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
              :data-level="driveSpaceLevel(volume)"
              :data-low="volume.free_percent < 12"
              :disabled="buildingPlan"
              :title="`${volume.root.replace('\\', '')} · ${formatBytes(volume.free_bytes)} ${t('可用', 'free')} (${Math.round(volume.free_percent)}%)`"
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
              :class="{ 'is-downloading': downloadingUpdate }"
              :disabled="downloadingUpdate"
              :title="
                downloadingUpdate
                  ? t(`正在下载 v${updateInfo.latest_version ?? ''} (${updateDownloadPercent ?? 0}%)`, `Downloading v${updateInfo.latest_version ?? ''} (${updateDownloadPercent ?? 0}%)`)
                  : downloadedUpdate
                    ? t(`点击安装 ${downloadedUpdate.file_name}`, `Install ${downloadedUpdate.file_name}`)
                    : t(`应用内下载并安装 v${updateInfo.latest_version ?? ''}`, `Download & install v${updateInfo.latest_version ?? ''}`)
              "
              :aria-label="
                downloadingUpdate
                  ? t(`下载中 ${updateDownloadPercent ?? 0}%`, `Downloading ${updateDownloadPercent ?? 0}%`)
                  : downloadedUpdate
                    ? t('安装更新', 'Install update')
                    : t(`下载 v${updateInfo.latest_version ?? ''}`, `Download v${updateInfo.latest_version ?? ''}`)
              "
              @click="handleUpdateAction"
            >
              <span v-if="downloadingUpdate" class="cd-ring-progress" aria-hidden="true">
                <svg width="30" height="30" viewBox="0 0 30 30">
                  <circle class="cd-ring-track" cx="15" cy="15" r="13" />
                  <circle
                    class="cd-ring-fill"
                    cx="15"
                    cy="15"
                    r="13"
                    :stroke-dasharray="81.68"
                    :stroke-dashoffset="81.68 * (1 - (updateDownloadPercent ?? 0) / 100)"
                  />
                </svg>
                <span class="cd-ring-value">{{ updateDownloadPercent ?? 0 }}</span>
              </span>
              <span v-else class="cd-update-btn-content">
                <Icon :name="downloadedUpdate ? 'check' : 'sparkles'" :size="13" />
                <span v-if="!sidebarCollapsed">
                  {{ downloadedUpdate ? t("安装", "Install") : t("更新", "Update") }}
                </span>
              </span>
            </button>
          </div>
        </div>
      </aside>

      <!-- Main Pane -->
      <div class="cd-main">
        <header class="cd-page-header" data-tauri-drag-region>
          <div class="cd-page-title" data-tauri-drag-region>
            <h1 data-tauri-drag-region>{{ pageTitle }}</h1>
            <span v-if="workspace === 'analysis' && selectedDrive" class="cd-scope cd-code" data-tauri-drag-region>
              {{ [selectedDrive.replace("\\", ""), currentVolume?.label].filter(Boolean).join(" ") }}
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
                :aria-label="t('AI 分析 (Ctrl+Shift+A)', 'AI Analysis (Ctrl+Shift+A)')"
                :title="t('AI 分析 (Ctrl+Shift+A)', 'AI Analysis (Ctrl+Shift+A)')"
                @click="aiDrawerOpen = !aiDrawerOpen"
              >
                <Icon name="robot" :size="21" />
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
              <div v-else-if="isCleaner && planResp" class="cd-control-row flex-wrap">
                <button
                  type="button"
                  class="cd-button cd-button-outline cd-button-sm"
                  :disabled="buildingPlan"
                  @click="runPlanEvaluation(selectedDrive, true, false)"
                >
                  <Icon name="search" :size="14" />
                  {{ t("完整检查", "Full check") }}
                </button>
                <button
                  type="button"
                  class="cd-button cd-button-primary cd-button-sm"
                  :disabled="buildingPlan"
                  @click="runPlanEvaluation(selectedDrive, true)"
                >
                  <Icon name="refresh" :size="14" />
                  {{ t("快速检查", "Quick check") }}
                </button>
              </div>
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
          <div
            class="cd-workspace"
            :class="{
              'is-fit': workspace === 'analysis',
              'is-hero': isCleaner && !planResp && !isEvaluatingCurrent,
            }"
          >
            <DiskAnalysis
              v-if="analysisVisited"
              v-show="workspace === 'analysis'"
              v-model:view="analysisView"
              @clear-history="clearAnalysisHistory"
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
              @clean-large-files="cleanLargeFiles"
              @large-file-executed="onInlineLargeFileExecuted"
              @open-recovery="openRecovery"
              @refresh-overview="refreshOverviewOnly"
            />

            <template v-if="workspace === 'cleanup'">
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
                      {{ t("已找到", "Found") }}
                      <strong>{{ formatBytes(evalProgress.found_bytes) }}</strong>
                    </span>
                  </div>
                </div>

                <!-- Summary Stat Cards + Clean Filter Bar -->
                <div v-if="planResp" class="cleanup-overview">
                  <div class="cleanup-stat-grid">
                    <div class="clean-space-summary">
                      <span class="cleanup-stat-head">{{ t("当前可用", "Free space") }}</span>
                      <strong class="cleanup-stat-val">{{ currentVolume ? formatBytes(currentVolume.free_bytes) : "—" }}</strong>
                      <span class="clean-meter" :data-low="spaceLow"><i :style="{width: usedPercent + '%'}" /></span>
                    </div>
                    <button
                      v-for="group in cleanupGroups"
                      :key="group.id"
                      type="button"
                      class="cleanup-stat-card"
                      :data-active="cleanerPreset === group.id"
                      :aria-pressed="cleanerPreset === group.id"
                      @click="toggleStatFilter(group.id)"
                    >
                      <span class="cleanup-stat-head">
                        <span class="cd-risk-dot" :data-risk="group.tier" aria-hidden="true" />
                        <span>{{ t(group.zh, group.en) }}</span>
                        <small>({{ cleanupGroupTotals[group.id].count }})</small>
                      </span>
                      <strong class="cleanup-stat-val cd-number">{{ formatBytes(cleanupGroupTotals[group.id].bytes) }}</strong>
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
                          :placeholder="t('名称或路径', 'Name or path')"
                        />
                      </label>
                    </div>
                    <div class="cd-control-row shrink-0">
                      <button
                        v-if="riskyFilteredCandidates.length"
                        type="button"
                        class="cd-button cd-button-outline cd-button-sm"
                        :class="{ 'cd-ai-busy-btn': impactBatchBusy }"
                        :disabled="impactBatchBusy || buildingPlan || isEvaluatingCurrent"
                        :title="t('按体积优先，基于脱敏特征评估中/高风险项', 'Assess medium/high-risk items by size (anonymized metadata)')"
                        @click="assessCandidatesImpact(riskyFilteredCandidates, true)"
                      >
                        <span v-if="impactBatchBusy" class="cd-spinner cd-spinner-xs" aria-hidden="true" />
                        <Icon v-else name="sparkles" :size="13" />
                        {{
                          impactBatchBusy
                            ? impactProgress.total
                              ? t(`评估中 ${impactProgress.done}/${impactProgress.total}`, `Assessing ${impactProgress.done}/${impactProgress.total}`)
                              : t("评估中…", "Assessing…")
                            : unassessedRiskyCandidates.length === 0
                              ? t("重新评估", "Re-assess")
                              : unassessedRiskyCandidates.length < riskyFilteredCandidates.length
                                ? t(`继续评估 (${unassessedRiskyCandidates.length})`, `Assess +${unassessedRiskyCandidates.length}`)
                                : t("风险评估", "Risk check")
                        }}
                      </button>
                      <button v-if="!currentPlanEntry?.quickOnly || showProjectScanBar"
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
                      <button type="button" class="cd-button cd-button-quiet cd-button-sm" @click="openSettings('cleanup')">
                        <Icon name="clock" :size="14" />{{ t("定时检查", "Scheduled checks") }}
                      </button>
                    </div>
                  </div>
                </div>

                <form
                  v-if="showProjectScanBar || cleanerPreset === 'cat:dev_toolchain'"
                  class="cd-control-row"
                  @submit="$event.preventDefault(); runContextualDevScan()"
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

                <div v-if="impactBatchBusy" class="cd-work-strip" role="status" aria-live="polite">
                  <div class="flex items-center gap-2 text-xs">
                    <div class="cd-work-dots" aria-hidden="true"><span /><span /><span /></div>
                    <Icon name="robot" :size="15" class="cd-pulse-icon shrink-0" style="color: var(--cd-accent)" />
                    <span class="font-medium truncate" style="color: var(--cd-ink)">
                      {{ impactPhaseLabel }}
                    </span>
                    <span class="cd-code cd-muted ml-auto shrink-0">
                      {{ (impactElapsedMs / 1000).toFixed(1) }}s
                    </span>
                    <button
                      type="button"
                      class="cd-button cd-button-quiet cd-button-xs shrink-0"
                      @click="cancelImpactAssessment"
                    >
                      {{ t("停止", "Stop") }}
                    </button>
                  </div>
                  <div class="cd-progress-track cd-progress-track-thin">
                    <div
                      v-if="impactProgressPct > 0"
                      class="cd-progress-fill"
                      :style="{ width: `${impactProgressPct}%` }"
                    />
                    <div v-else class="cd-progress-fill cd-progress-indeterminate" />
                  </div>
                </div>

                <p v-if="impactError" class="cd-inline-note cd-error text-xs" role="alert">
                  {{ impactError }}
                </p>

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

                <div v-else-if="!planResp" class="cleanup-hero">
                  <div class="clean-start">
                    <div class="drive-gauge" :data-low="spaceLow">
                      <svg viewBox="0 0 160 160" aria-hidden="true">
                        <circle cx="80" cy="80" r="68" pathLength="100" />
                        <circle cx="80" cy="80" r="68" pathLength="100"
                          :stroke-dasharray="`${usedPercent} 100`" transform="rotate(-90 80 80)" />
                      </svg>
                      <div>
                        <Icon name="hard-drive" :size="24" />
                        <strong>{{ currentVolume ? Math.floor(usedPercent) + "%" : "—" }}</strong>
                        <small>{{ t("已用空间", "Used") }}</small>
                      </div>
                    </div>
                    <div class="clean-start-copy">
                      <div class="cd-control-row">
                        <strong>{{ selectedDrive.slice(0,2) }} {{ currentVolume?.label }}</strong>
                        <span v-if="spaceLow" class="clean-low">{{ t("空间不足", "Low space") }}</span>
                      </div>
                      <h2>{{ currentVolume ? formatBytes(currentVolume.free_bytes) : "—" }}
                        <span>{{ t("可用", "free") }}<template v-if="currentVolume"> / {{ formatBytes(currentVolume.total_bytes) }}</template></span>
                      </h2>
                      <p>{{ t("先检查临时文件和常用软件缓存，确认后再清理。", "Check temporary files and app caches. You decide what to clean.") }}</p>
                      <div class="cleanup-hero-actions">
                        <button class="cd-button cd-button-primary" :disabled="buildingPlan" @click="runPlanEvaluation(selectedDrive, true)">
                          <Icon name="zap" :size="16" />{{ t("快速检查", "Quick check") }}
                        </button>
                        <button class="cd-button cd-button-outline" :disabled="buildingPlan" @click="runPlanEvaluation(selectedDrive, true, false)">
                          <Icon name="search" :size="15" />{{ t("完整检查", "Full check") }}
                        </button>
                      </div>
                    </div>
                  </div>
                  <div class="cleanup-hero-links">
                    <button class="cd-button cd-button-quiet cd-button-sm" @click="showLargeFiles">
                      <Icon name="folder" :size="15" />{{ t("查看大文件", "Large files") }}
                    </button>
                    <button class="cd-button cd-button-quiet cd-button-sm" @click="openSettings('cleanup')">
                      <Icon name="clock" :size="15" />{{ t("定时检查", "Scheduled checks") }}
                    </button>
                  </div>
                  <small v-if="driveSnapshot" class="cd-muted">
                    {{ t("上次空间分析", "Previous analysis") }} · {{ new Date(driveSnapshot.scanned_at).toLocaleString() }}
                    · {{ formatBytes(driveSnapshot.accounting.measured_ondisk_bytes) }}
                  </small>
                </div>

                <div v-else-if="!filteredCandidates.length" class="cd-empty" role="status">
                  <span>{{ planResp.summary.candidates.length
                    ? t("无匹配项", "No matching items")
                    : t(`${selectedDrive.replace("\\", "")} 盘未发现可清理项`, `No cleanable items found on ${selectedDrive.replace("\\", "")}`) }}</span>
                  <button
                    v-if="!planResp.summary.candidates.length && currentPlanEntry?.quickOnly"
                    type="button"
                    class="cd-button cd-button-outline cd-button-sm"
                    :disabled="buildingPlan"
                    @click="runPlanEvaluation(selectedDrive, true, false)"
                  >
                    <Icon name="search" :size="14" />
                    {{ t("完整检查", "Full check") }}
                  </button>
                </div>

                <div v-else class="cleanup-sections">
                  <section
                    v-for="section in cleanupSections"
                    :key="section.id"
                    class="cleanup-section"
                    :data-section="section.id"
                  >
                    <header v-if="cleanupSections.length > 1" class="cleanup-section-head">
                      <span>
                        <strong>{{ t(section.titleZh, section.titleEn) }}</strong>
                        <small class="cd-code cd-muted ml-2">{{ section.rows.length }} {{ t("项", "items") }}</small>
                      </span>
                      <span class="cd-number cd-muted">{{ formatBytes(section.bytes) }}</span>
                    </header>
                    <div
                      class="cleanup-list"
                      :class="{
                        'is-special-list': section.id === 'special',
                        'is-en': locale === 'en',
                      }"
                    >
                      <div
                        v-for="{ candidate, action, key } in section.rows"
                        :key="key"
                        class="cleanup-item"
                      >
                        <div class="cleanup-row" :class="{ 'is-ai-assessing': isImpactBusy(candidate) }">
                          <input
                            v-if="isCleanupAction(candidate)"
                            type="checkbox"
                            :aria-label="formatCandidateDisplayName(candidate, locale)"
                            :disabled="!selectablePathCount(candidate)"
                            :checked="pathSelectionCount(candidate) > 0 && pathSelectionCount(candidate) === selectablePathCount(candidate)"
                            :indeterminate="pathSelectionCount(candidate) > 0 && pathSelectionCount(candidate) < selectablePathCount(candidate)"
                            @change="changePathSelection(candidate, candidate.matched_paths, ($event.target as HTMLInputElement).checked)"
                          />
                          <button
                            class="cleanup-disclosure"
                            :aria-expanded="expandedRuleIds.has(candidate.rule_id)"
                            :aria-controls="(action && !action.run) || expandedRuleIds.has(candidate.rule_id) ? `cleanup-detail-${candidate.rule_id}` : undefined"
                            @click="toggleRuleExpand(candidate.rule_id)"
                          >
                            <span class="cleanup-text-col">
                              <strong class="cleanup-title flex items-center gap-1.5 min-w-0">
                                <span class="truncate">{{ formatCandidateDisplayName(candidate, locale) }}</span>
                                <span
                                  v-if="isImpactBusy(candidate)"
                                  class="hw-chip hw-chip-info cd-ai-assessing-chip shrink-0"
                                >
                                  <span class="cd-spinner cd-spinner-xs" aria-hidden="true" />
                                  {{ t("评估中", "Assessing") }}
                                </span>
                                <span
                                  v-else-if="getImpactFor(candidate)"
                                  :class="impactVerdictMeta(getImpactFor(candidate)!.verdict, locale).chipClass"
                                  class="shrink-0"
                                >
                                  {{ impactVerdictMeta(getImpactFor(candidate)!.verdict, locale).label }}
                                </span>
                              </strong>
                              <span class="cleanup-sub-row">
                                <small class="truncate min-w-0">
                                  {{ locale === "zh" ? candidate.description_zh : candidate.description_en }}
                                </small>
                                <span
                                  v-if="planResp?.history_notes?.[candidate.rule_id]"
                                  class="cd-sub-flag is-warn"
                                  :title="t('依据本机恢复记录，本次不自动勾选', 'Not selected based on local recovery records')"
                                >
                                  · {{ planResp.history_notes[candidate.rule_id] === "restored" ? t("曾还原", "Restored before") : t("近 30 天重复隔离", "Repeated quarantine in 30 days") }}
                                </span>
                                <span
                                  v-if="isCleanupAction(candidate) && candidate.rebuild_cost === 'redownload'"
                                  class="cd-sub-flag"
                                  :title="t('清理后按需重新下载', 'Redownloads on demand')"
                                >
                                  · {{ t("按需重下", "Redownloads") }}
                                </span>
                              </span>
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
                                v-if="!action"
                                :name="expandedRuleIds.has(candidate.rule_id) ? 'chevron-down' : 'chevron-right'"
                                :size="14"
                              />
                            </span>
                          </button>
                          <button
                            v-if="action"
                            type="button"
                            class="cleanup-row-link"
                            :aria-expanded="action.run ? undefined : expandedRuleIds.has(candidate.rule_id)"
                            :aria-controls="action.run ? undefined : `cleanup-detail-${candidate.rule_id}`"
                            :aria-label="specialToolStatus[key] ? `${t(action.labelZh, action.labelEn)} · ${specialToolStatus[key]}` : undefined"
                            @click="action.run ? action.run() : toggleRuleExpand(candidate.rule_id)"
                          >
                            <span class="truncate">{{ specialToolStatus[key] || t(action.labelZh, action.labelEn) }}</span>
                            <Icon
                              :name="!action.run && expandedRuleIds.has(candidate.rule_id) ? 'chevron-down' : 'chevron-right'"
                              :size="13"
                            />
                          </button>
                        </div>
                        <div
                          v-if="action?.tool || action?.audit || action?.vhdx"
                          v-show="expandedRuleIds.has(candidate.rule_id)"
                          :id="`cleanup-detail-${candidate.rule_id}`"
                          class="cleanup-inline-panel"
                        >
                          <div class="flex flex-wrap items-center justify-between gap-2 mb-2.5">
                            <span class="text-[11px] cd-muted">
                              {{ t("脱敏特征风险评估", "Anonymized risk check") }}
                            </span>
                            <div class="flex items-center gap-1.5">
                              <button
                                type="button"
                                class="cd-button cd-button-outline cd-button-xs"
                                :class="{ 'cd-ai-busy-btn': isImpactBusy(candidate) }"
                                :disabled="isImpactBusy(candidate)"
                                :title="t('基于脱敏特征评估清理影响', 'Assess impact via anonymized metadata')"
                                @click="assessCandidatesImpact([candidate])"
                              >
                                <span v-if="isImpactBusy(candidate)" class="cd-spinner cd-spinner-xs" aria-hidden="true" />
                                <Icon v-else name="sparkles" :size="12" />
                                {{
                                  isImpactBusy(candidate)
                                    ? t("评估中…", "Assessing…")
                                    : getImpactFor(candidate)
                                      ? t("重新评估", "Re-assess")
                                      : t("风险评估", "Risk check")
                                }}
                              </button>
                              <button
                                type="button"
                                class="cd-button cd-button-quiet cd-button-xs"
                                @click="askAiAboutCandidate(candidate)"
                              >
                                {{ t("追问 AI", "Ask AI") }}
                              </button>
                            </div>
                          </div>
                          <div v-if="isImpactBusy(candidate)" class="cd-work-strip mb-3" role="status">
                            <div class="flex items-center gap-2 text-xs">
                              <div class="cd-work-dots" aria-hidden="true"><span /><span /><span /></div>
                              <span>{{ t("风险评估中…", "Assessing risk…") }}</span>
                            </div>
                            <div class="cd-progress-track cd-progress-track-thin">
                              <div class="cd-progress-fill cd-progress-indeterminate" />
                            </div>
                          </div>
                          <div v-if="getImpactFor(candidate)" class="cd-ai-impact-card mb-3">
                            <div class="flex flex-wrap items-center justify-between gap-1.5">
                              <span :class="impactVerdictMeta(getImpactFor(candidate)!.verdict, locale).chipClass">
                                {{ impactVerdictMeta(getImpactFor(candidate)!.verdict, locale).label }}
                              </span>
                              <span v-if="getImpactFor(candidate)!.evidenceSummary" class="text-[11px] cd-muted cd-code">
                                {{ getImpactFor(candidate)!.evidenceSummary }}
                              </span>
                            </div>
                            <dl class="cd-ai-impact-grid">
                              <div>
                                <dt>{{ t("影响", "Impact") }}</dt>
                                <dd>{{ getImpactFor(candidate)!.impact }}</dd>
                              </div>
                              <div v-if="getImpactFor(candidate)!.recovery">
                                <dt>{{ t("恢复", "Recovery") }}</dt>
                                <dd>{{ getImpactFor(candidate)!.recovery }}</dd>
                              </div>
                              <div v-if="getImpactFor(candidate)!.recommendation">
                                <dt>{{ t("建议", "Action") }}</dt>
                                <dd>{{ getImpactFor(candidate)!.recommendation }}</dd>
                              </div>
                            </dl>
                          </div>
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
                            <div class="flex items-center gap-1.5 shrink-0">
                              <button
                                type="button"
                                class="cd-button cd-button-outline cd-button-xs"
                                :class="{ 'cd-ai-busy-btn': isImpactBusy(candidate) }"
                                :disabled="isImpactBusy(candidate)"
                                :title="t('基于脱敏特征评估清理影响', 'Assess impact via anonymized metadata')"
                                @click="assessCandidatesImpact([candidate])"
                              >
                                <span v-if="isImpactBusy(candidate)" class="cd-spinner cd-spinner-xs" aria-hidden="true" />
                                <Icon v-else name="sparkles" :size="12" />
                                {{
                                  isImpactBusy(candidate)
                                    ? t("评估中…", "Assessing…")
                                    : getImpactFor(candidate)
                                      ? t("重新评估", "Re-assess")
                                      : t("风险评估", "Risk check")
                                }}
                              </button>
                              <button
                                type="button"
                                class="cd-button cd-button-quiet cd-button-xs"
                                @click="askAiAboutCandidate(candidate)"
                              >
                                {{ t("追问 AI", "Ask AI") }}
                              </button>
                              <button v-if="isCleanupAction(candidate)" type="button"
                                class="cd-button cd-button-quiet cd-button-xs" :disabled="savingRetention"
                                @click="setCleanupRuleDisabled(candidate.rule_id, true)">
                                {{ t("停用规则", "Disable rule") }}
                              </button>
                            </div>
                          </div>
                          <div v-if="isImpactBusy(candidate)" class="cd-work-strip my-1.5" role="status">
                            <div class="flex items-center gap-2 text-xs">
                              <div class="cd-work-dots" aria-hidden="true"><span /><span /><span /></div>
                              <span>{{ t("风险评估中…", "Assessing risk…") }}</span>
                            </div>
                            <div class="cd-progress-track cd-progress-track-thin">
                              <div class="cd-progress-fill cd-progress-indeterminate" />
                            </div>
                          </div>
                          <div v-if="getImpactFor(candidate)" class="cd-ai-impact-card my-1.5">
                            <div class="flex flex-wrap items-center justify-between gap-1.5">
                              <span :class="impactVerdictMeta(getImpactFor(candidate)!.verdict, locale).chipClass">
                                {{ impactVerdictMeta(getImpactFor(candidate)!.verdict, locale).label }}
                              </span>
                              <span v-if="getImpactFor(candidate)!.evidenceSummary" class="text-[11px] cd-muted cd-code">
                                {{ getImpactFor(candidate)!.evidenceSummary }}
                              </span>
                            </div>
                            <dl class="cd-ai-impact-grid">
                              <div>
                                <dt>{{ t("影响", "Impact") }}</dt>
                                <dd>{{ getImpactFor(candidate)!.impact }}</dd>
                              </div>
                              <div v-if="getImpactFor(candidate)!.recovery">
                                <dt>{{ t("恢复", "Recovery") }}</dt>
                                <dd>{{ getImpactFor(candidate)!.recovery }}</dd>
                              </div>
                              <div v-if="getImpactFor(candidate)!.recommendation">
                                <dt>{{ t("建议", "Action") }}</dt>
                                <dd>{{ getImpactFor(candidate)!.recommendation }}</dd>
                              </div>
                            </dl>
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
                              <span v-else-if="!canSelectPath(path)" class="cd-muted">{{ t("路径重叠", "Overlaps") }}</span>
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
                  </section>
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

              <AppUninstallPanel
                v-else-if="cleanupView === 'apps'"
                :locale="locale"
                :default-track="defaultTrack"
                :default-cooling-hours="defaultCoolingHours"
                :cross-drive-fallback="crossDriveFallback"
                @refresh-overview="refreshOverviewOnly"
              />

              <OrphansImPanel
                v-else-if="cleanupView === 'specialists'"
                :locale="locale"
                :volumes="overview?.volumes ?? []"
                :default-track="defaultTrack"
                :default-cooling-hours="defaultCoolingHours"
                :cross-drive-fallback="crossDriveFallback"
                :refresh-seq="imRefreshSeq"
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
                <button type="button" :aria-pressed="recoverySection === 'android'" @click="recoverySection = 'android'">
                  {{ t("手机备份", "Phone backups") }}
                </button>
              </nav>
              <AndroidBackups v-if="recoverySection === 'android'" :locale="locale" />
              <VaultRecyclePanel v-else :section="recoverySection" :locale="locale" :drive="selectedDrive"
                :volumes="overview?.volumes ?? []" :initial-session-id="recoverySession"
                @refresh-overview="refreshOverviewOnly" />
            </template>
            <SystemPanel v-else-if="workspace === 'system' && !settingsOpen" :locale="locale" />
            <AndroidStoragePanel
              v-if="androidVisited"
              v-show="workspace === 'android' && !settingsOpen"
              :active="workspace === 'android' && !settingsOpen"
              :locale="locale"
              :volumes="overview?.volumes ?? []"
            />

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
              @scanning-change="setDupScanning(dupDrive, $event)"
              @refresh-overview="refreshOverviewOnly"
            />
          </div>
        </main>

        <div v-if="isCleaner && (selectedCandidatesList.length || checkableAllCandidates.length)" class="cd-action-bar">
          <span v-if="selectedCandidatesList.length" class="clean-selection">
            <span>{{ t("已选", "Selected") }} <strong class="cd-number">{{ formatBytes(selectedBytesTotal) }}</strong>
              · {{ selectedPathCount }} {{ t("个路径", "paths") }}
            </span>
            <small class="cd-muted">
              {{ defaultTrack === "permanent_delete"
                ? t("永久性删除", "Permanent delete")
                : defaultTrack === "cross_volume"
                  ? t("跨盘隔离区", "Cross-drive vault")
                  : defaultTrack === "same_volume"
                    ? t("同盘隔离区", "Same-drive vault")
                    : t("系统回收站", "Recycle Bin") }}
              · {{ defaultTrack === 'cross_volume' || defaultTrack === 'permanent_delete' ? t("核对后估算原盘收益", "Check for estimate") : t("本盘立即增加 0 B", "0 B immediately") }}
            </small>

            <small v-if="hiddenSelectionCount" class="cd-muted" role="status">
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

    <LocalPreview v-if="previewState" :locale="locale" />
    <ApprovalDrawer
      v-if="approvalPlan"
      :plan="approvalPlan"
      :volumes="overview?.volumes ?? []"
      :locale="locale"
      :default-track="defaultTrack"
      :default-cooling-hours="defaultCoolingHours"
      :hidden-path-count="approvalHiddenCount"
      :candidates="allCandidates"
      :ai-endpoint="aiEndpoint"
      :ai-model="aiModel"
      :ai-api-key="aiKey"
      @close="approvalPlan = null"
      @executed="onPlanExecuted"
      @open-recovery="openRecovery"
      @update:default-track="defaultTrack = $event"
      @configure-ai="openAiSettingsFromDrawer"
    />

    <AiAnalysisDrawer
      ref="aiDrawerRef"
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
